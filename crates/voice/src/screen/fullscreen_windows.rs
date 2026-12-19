// RustCord's own (MIT OR Apache-2.0, like the rest of this crate). See crates/voice/NOTICE.md.
//! Games in exclusive fullscreen, which Windows can't capture on some PCs.
//!
//! A graphics driver can switch a game whose window exactly covers its screen to exclusive
//! fullscreen (NVIDIA's OpenGL does this for Minecraft Java). The game's pictures then go to
//! the display directly. On Windows 11 24H2 and later with more than one screen, they reach
//! neither Windows Graphics Capture nor Desktop Duplication (OBS issue 14021). The stream
//! shows the last picture, and the pointer RustCord draws keeps moving over it.
//!
//! The driver does this only for a window that is exactly the size of its screen. So while a
//! share's picture stands still and Windows reports its screen exclusively owned, RustCord
//! makes the game's window one pixel taller, with the extra row off the screen. The game is
//! composed and captured again, and Windows still treats it as fullscreen: the taskbar stays
//! hidden and notifications are held back. The window gets its size back when the share ends
//! or the setting is turned off.
//!
//! What to do is decided by `step`, from what a `Look` sees, so it is tested without windows.
#![allow(unsafe_code)]

use super::cursor::Target;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Wdk::Graphics::Direct3D::{
    D3DKMT_CHECKVIDPNEXCLUSIVEOWNERSHIP, D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME,
    D3DKMTCheckVidPnExclusiveOwnership, D3DKMTCloseAdapter, D3DKMTOpenAdapterFromGdiDisplayName,
};
use windows::Win32::{
    Foundation::{
        HWND, RECT, STATUS_GRAPHICS_PRESENT_OCCLUDED, STATUS_GRAPHICS_VIDPN_SOURCE_IN_USE,
    },
    Graphics::Gdi::{
        GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO, MONITORINFOEXW,
        MonitorFromRect, MonitorFromWindow,
    },
    System::Threading::GetCurrentProcessId,
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::{
            GetForegroundWindow, GetWindowPlacement, GetWindowRect, GetWindowThreadProcessId,
            IsIconic, IsWindow, IsWindowVisible, SW_SHOWMINNOACTIVE, SWP_ASYNCWINDOWPOS,
            SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowPlacement, SetWindowPos,
            WINDOWPLACEMENT, WPF_ASYNCWINDOWPLACEMENT,
        },
    },
};

/// How often a share looks for a frozen fullscreen game.
const CHECK_EVERY: Duration = Duration::from_millis(500);
/// How long the picture must stand still first. A game that is only paused shows a still
/// picture too, but its screen isn't exclusively owned, or Windows still captures it.
const STILL_FOR: Duration = Duration::from_millis(1500);
/// How long a taller window has to unfreeze the picture. A game that puts its own size back
/// sooner than this refuses the taller one.
const VERIFY_FOR: Duration = Duration::from_secs(3);
/// After this many refusals in a row, a game is left alone for the rest of the share.
const MAX_REFUSALS: u8 = 3;

/// When the shared picture last changed. Each picture is sampled before the pointer is drawn
/// into it, so a pointer moving over a frozen game doesn't count as a change.
pub(super) struct Freshness {
    origin: Instant,
    /// When it last changed, in milliseconds after `origin`.
    changed: AtomicU64,
    fingerprint: AtomicU64,
}

impl Freshness {
    pub(super) fn new() -> Self {
        Self {
            origin: Instant::now(),
            changed: AtomicU64::new(0),
            fingerprint: AtomicU64::new(0),
        }
    }

    /// One BGRA picture whose rows lie `width * 4` bytes apart.
    pub(super) fn record(&self, picture: &[u8], width: u32, height: u32) {
        let print = fingerprint(picture, width as usize, height as usize);
        if self.fingerprint.swap(print, Ordering::Relaxed) != print {
            self.changed
                .store(self.millis(Instant::now()), Ordering::Relaxed);
        }
    }

    fn millis(&self, at: Instant) -> u64 {
        u64::try_from(at.saturating_duration_since(self.origin).as_millis()).unwrap_or(u64::MAX)
    }

    fn still_for(&self, now: Instant) -> Duration {
        let changed = self.changed.load(Ordering::Relaxed);
        Duration::from_millis(self.millis(now).saturating_sub(changed))
    }

    fn changed_since(&self, at: Instant) -> bool {
        self.changed.load(Ordering::Relaxed) > self.millis(at)
    }
}

/// A hash of a 32 x 18 grid of a BGRA picture's pixels (alpha left out): cheap next to the
/// copy each picture already gets, and any change a viewer would notice moves it.
fn fingerprint(picture: &[u8], width: usize, height: usize) -> u64 {
    const COLUMNS: usize = 32;
    const ROWS: usize = 18;
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    if width == 0 || height == 0 {
        return hash;
    }
    for row in 0..ROWS {
        let y = (row * 2 + 1) * height / (ROWS * 2);
        for column in 0..COLUMNS {
            let x = (column * 2 + 1) * width / (COLUMNS * 2);
            let at = (y * width + x) * 4;
            for &byte in picture.get(at..at + 3).unwrap_or_default() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    hash
}

/// A game window in exclusive fullscreen. The process and thread tell it apart from a later
/// window that gets the same handle.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Game {
    window: isize,
    process: u32,
    thread: u32,
    /// Its screen's rectangle, which is also its own.
    screen: RECT,
}

impl Game {
    fn handle(&self) -> HWND {
        HWND(self.window as *mut _)
    }

    fn who(&self) -> (isize, u32) {
        (self.window, self.process)
    }
}

/// A game window this share made taller.
#[derive(Debug, PartialEq)]
struct Applied {
    game: Game,
    taller: RECT,
    asked: Instant,
    /// When it was first seen taller (the resize is asynchronous).
    held_since: Option<Instant>,
    /// Whether it was minimized since: then the size it comes back with is the game's doing
    /// (Minecraft fits itself to its screen again after Alt-Tab), not a refusal.
    minimized: bool,
}

impl Applied {
    fn new(game: Game, now: Instant) -> Self {
        Self {
            game,
            taller: one_pixel_taller(game.screen),
            asked: now,
            held_since: None,
            minimized: false,
        }
    }
}

/// How a window made taller looks now.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Seen {
    /// Closed (or its handle belongs to another window now).
    Gone,
    Minimized,
    Taller,
    /// Back at its screen's size, or not yet resized.
    Original,
    /// Resized by the game or its player: its size is its own now.
    Other,
}

/// What the share sees on each check.
trait Look {
    /// How long the shared picture has stood still.
    fn still_for(&self, now: Instant) -> Duration;
    /// Whether the shared picture changed after `at`.
    fn changed_since(&self, at: Instant) -> bool;
    /// The shared game, if it is in front, exactly covers its screen, and a driver owns that
    /// screen exclusively.
    fn frozen_game(&self) -> Option<Game>;
    fn seen(&self, applied: &Applied) -> Seen;
    /// Whether a driver still owns the screen at `screen` exclusively.
    fn owned(&self, screen: RECT) -> bool;
}

#[derive(Debug, PartialEq)]
enum Action {
    None,
    /// Make this game taller, after giving the window made taller before its size back.
    Grow {
        game: Game,
        previous: Option<Applied>,
    },
    /// The setting was turned off.
    GiveBack(Applied),
    /// A taller window didn't unfreeze the picture.
    GiveUp(Applied),
}

#[derive(Default)]
struct State {
    taller: Option<Applied>,
    /// The frozen game the last check saw: a game is made taller only when two checks in a
    /// row see it.
    candidate: Option<Game>,
    /// Games that put their own size back, by how many times in a row.
    refusals: Vec<((isize, u32), u8)>,
    /// Games the fix didn't help, that refused it too often, or that can't be resized.
    left_alone: Vec<(isize, u32)>,
}

impl State {
    fn refused(&mut self, who: (isize, u32)) {
        let count = match self.refusals.iter_mut().find(|(game, _)| *game == who) {
            Some((_, count)) => {
                *count += 1;
                *count
            }
            None => {
                self.refusals.push((who, 1));
                1
            }
        };
        if count >= MAX_REFUSALS {
            log::info!("Go Live: the fullscreen game keeps its own window size; it is left alone");
            self.refusals.retain(|(game, _)| *game != who);
            self.left_alone.push(who);
        }
    }
}

/// One check: what to do, from what `look` sees.
fn step(state: &mut State, now: Instant, enabled: bool, look: &impl Look) -> Action {
    if !enabled {
        state.candidate = None;
        return state.taller.take().map_or(Action::None, Action::GiveBack);
    }
    if let Some(applied) = &mut state.taller {
        match look.seen(applied) {
            Seen::Minimized => applied.minimized = true,
            Seen::Taller => {
                let held = *applied.held_since.get_or_insert(now);
                let who = applied.game.who();
                if now >= held + VERIFY_FOR {
                    state.refusals.retain(|(game, _)| *game != who);
                }
                if now >= applied.asked + VERIFY_FOR
                    && !look.changed_since(applied.asked)
                    && look.owned(applied.game.screen)
                {
                    state.left_alone.push(who);
                    return state.taller.take().map_or(Action::None, Action::GiveUp);
                }
            }
            // The resize may still be on its way.
            Seen::Original
                if applied.held_since.is_none()
                    && !applied.minimized
                    && now < applied.asked + VERIFY_FOR => {}
            seen => {
                let refused = seen == Seen::Original
                    && !applied.minimized
                    && applied
                        .held_since
                        .is_none_or(|held| now < held + VERIFY_FOR);
                let who = applied.game.who();
                state.taller = None;
                if refused {
                    state.refused(who);
                }
            }
        }
    }
    if look.still_for(now) < STILL_FOR {
        state.candidate = None;
        return Action::None;
    }
    let taller = state.taller.as_ref().map(|applied| applied.game.who());
    let game = look
        .frozen_game()
        .filter(|game| Some(game.who()) != taller && !state.left_alone.contains(&game.who()));
    let seen_twice = game.is_some() && game == state.candidate;
    state.candidate = game;
    match game {
        Some(game) if seen_twice => {
            state.candidate = None;
            Action::Grow {
                game,
                previous: state.taller.take(),
            }
        }
        _ => Action::None,
    }
}

/// Watches one share for a game whose exclusive fullscreen froze the picture, and makes that
/// game's window one pixel taller while the share runs. Dropping it gives the window back
/// its size.
pub(crate) struct Watch {
    target: Target,
    freshness: Arc<Freshness>,
    next_check: Instant,
    state: State,
}

impl Watch {
    pub(super) fn new(target: Target, freshness: Arc<Freshness>) -> Self {
        Self {
            target,
            freshness,
            next_check: Instant::now() + STILL_FOR,
            state: State::default(),
        }
    }

    /// Cheap enough for every turn of the share's loop: it looks only every `CHECK_EVERY`.
    pub(crate) fn tick(&mut self) {
        let now = Instant::now();
        if now < self.next_check {
            return;
        }
        self.next_check = now + CHECK_EVERY;
        in_physical_pixels(|| self.check(now));
    }

    fn check(&mut self, now: Instant) {
        let desktop = Desktop {
            target: self.target,
            freshness: &self.freshness,
        };
        match step(
            &mut self.state,
            now,
            crate::settings::fullscreen_fix(),
            &desktop,
        ) {
            Action::None => {}
            Action::GiveBack(applied) => give_back(&applied),
            Action::GiveUp(applied) => {
                log::info!(
                    "Go Live: a taller window didn't unfreeze the fullscreen game; its size is given back"
                );
                give_back(&applied);
            }
            Action::Grow { game, previous } => {
                if let Some(previous) = previous {
                    give_back(&previous);
                }
                let applied = Applied::new(game, now);
                if move_to(game.handle(), applied.taller).is_err() {
                    // A game running as administrator, for one.
                    log::info!(
                        "Go Live: the shared game is in exclusive fullscreen, which Windows can't capture here, and its window can't be resized"
                    );
                    self.state.left_alone.push(game.who());
                    return;
                }
                log::info!(
                    "Go Live: the shared game is in exclusive fullscreen, which Windows can't capture here; its window is one pixel taller while the stream runs"
                );
                self.state.taller = Some(applied);
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(applied) = self.state.taller.take() {
            in_physical_pixels(|| give_back(&applied));
        }
    }
}

/// The real screens and windows.
struct Desktop<'a> {
    target: Target,
    freshness: &'a Freshness,
}

impl Look for Desktop<'_> {
    fn still_for(&self, now: Instant) -> Duration {
        self.freshness.still_for(now)
    }

    fn changed_since(&self, at: Instant) -> bool {
        self.freshness.changed_since(at)
    }

    /// The shared window itself, or for a shared screen, the window in front on it.
    fn frozen_game(&self) -> Option<Game> {
        // SAFETY: plain queries; stale handles only make them fail or return null.
        unsafe {
            let front = GetForegroundWindow();
            if front.is_invalid() {
                return None;
            }
            // Never another window than the one shared.
            if let Target::Window(shared) = self.target
                && front != shared
            {
                return None;
            }
            let monitor = monitor_of(front)?;
            if let Target::Display(shared) = self.target
                && monitor != shared
            {
                return None;
            }
            if !IsWindowVisible(front).as_bool() || IsIconic(front).as_bool() {
                return None;
            }
            let mut process = 0;
            let thread = GetWindowThreadProcessId(front, Some(&mut process));
            // Never RustCord's own window.
            if thread == 0 || process == GetCurrentProcessId() {
                return None;
            }
            let screen = monitor_rect(monitor)?;
            (window_rect(front)? == screen && exclusively_owned(monitor)).then_some(Game {
                window: front.0 as isize,
                process,
                thread,
                screen,
            })
        }
    }

    fn seen(&self, applied: &Applied) -> Seen {
        seen(applied)
    }

    fn owned(&self, screen: RECT) -> bool {
        // SAFETY: a plain query on a local rectangle.
        let monitor = unsafe { MonitorFromRect(&screen, MONITOR_DEFAULTTONULL) };
        !monitor.is_invalid() && exclusively_owned(monitor)
    }
}

fn seen(applied: &Applied) -> Seen {
    let game = &applied.game;
    let window = game.handle();
    let mut process = 0;
    // SAFETY: plain queries; a stale handle only makes them fail.
    unsafe {
        if !IsWindow(Some(window)).as_bool()
            || GetWindowThreadProcessId(window, Some(&mut process)) != game.thread
            || process != game.process
        {
            return Seen::Gone;
        }
        if IsIconic(window).as_bool() {
            return Seen::Minimized;
        }
    }
    match window_rect(window) {
        Some(rect) if rect == applied.taller => Seen::Taller,
        Some(rect) if rect == game.screen => Seen::Original,
        Some(_) => Seen::Other,
        None => Seen::Gone,
    }
}

/// The window gets its own size back, unless it was resized since. Also when the resize is
/// still on its way: requests are handled in order, so this one lands after it.
fn give_back(applied: &Applied) {
    match seen(applied) {
        Seen::Taller | Seen::Original => {
            let _ = move_to(applied.game.handle(), applied.game.screen);
        }
        Seen::Minimized => give_back_minimized(applied),
        Seen::Gone | Seen::Other => {}
    }
}

/// A minimized window comes back at the size it had: that size becomes its screen's again.
fn give_back_minimized(applied: &Applied) {
    let window = applied.game.handle();
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: `placement` is a correctly sized WINDOWPLACEMENT; a stale handle only fails.
    if unsafe { GetWindowPlacement(window, &mut placement) }.is_err() {
        return;
    }
    let (normal, taller, original) = (
        placement.rcNormalPosition,
        applied.taller,
        applied.game.screen,
    );
    let size = |rect: RECT| (rect.right - rect.left, rect.bottom - rect.top);
    if size(normal) != size(taller) {
        return;
    }
    // The placement is measured from the screen's work area, so it moves by the difference.
    placement.rcNormalPosition = RECT {
        left: normal.left + original.left - taller.left,
        top: normal.top + original.top - taller.top,
        right: normal.right + original.right - taller.right,
        bottom: normal.bottom + original.bottom - taller.bottom,
    };
    placement.showCmd = SW_SHOWMINNOACTIVE.0 as u32;
    placement.flags |= WPF_ASYNCWINDOWPLACEMENT;
    // SAFETY: as above.
    let _ = unsafe { SetWindowPlacement(window, &placement) };
}

/// Asynchronously: a game that doesn't answer its messages can't hold up the share.
fn move_to(window: HWND, rect: RECT) -> windows::core::Result<()> {
    // SAFETY: a stale or foreign handle only makes the call fail.
    unsafe {
        SetWindowPos(
            window,
            None,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        )
    }
}

/// `screen` one pixel taller, toward a side with no other screen (so the extra row shows
/// nowhere), or downward if both have one.
fn one_pixel_taller(screen: RECT) -> RECT {
    let below = RECT {
        top: screen.bottom,
        bottom: screen.bottom + 1,
        ..screen
    };
    let above = RECT {
        top: screen.top - 1,
        bottom: screen.top,
        ..screen
    };
    // SAFETY: plain queries on local rectangles.
    let free = |strip: RECT| unsafe { MonitorFromRect(&strip, MONITOR_DEFAULTTONULL) }.is_invalid();
    if free(below) || !free(above) {
        RECT {
            bottom: screen.bottom + 1,
            ..screen
        }
    } else {
        RECT {
            top: screen.top - 1,
            ..screen
        }
    }
}

/// Whether a graphics driver owns `monitor` exclusively: a game presents to it directly,
/// past the desktop's composition.
fn exclusively_owned(monitor: HMONITOR) -> bool {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `info` is a correctly sized MONITORINFOEXW; the adapter opened from its device
    // name is closed again below.
    unsafe {
        if !GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()).as_bool() {
            return false;
        }
        let mut adapter = D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME {
            DeviceName: info.szDevice,
            ..Default::default()
        };
        if D3DKMTOpenAdapterFromGdiDisplayName(&mut adapter).is_err() {
            return false;
        }
        let status = D3DKMTCheckVidPnExclusiveOwnership(&D3DKMT_CHECKVIDPNEXCLUSIVEOWNERSHIP {
            hAdapter: adapter.hAdapter,
            VidPnSourceId: adapter.VidPnSourceId,
        });
        let _ = D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
            hAdapter: adapter.hAdapter,
        });
        status == STATUS_GRAPHICS_PRESENT_OCCLUDED || status == STATUS_GRAPHICS_VIDPN_SOURCE_IN_USE
    }
}

fn monitor_of(window: HWND) -> Option<HMONITOR> {
    // SAFETY: a plain query; a stale handle returns null.
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONULL) };
    (!monitor.is_invalid()).then_some(monitor)
}

fn monitor_rect(monitor: HMONITOR) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a correctly sized MONITORINFO; a stale handle only fails.
    unsafe { GetMonitorInfoW(monitor, &mut info) }
        .as_bool()
        .then_some(info.rcMonitor)
}

fn window_rect(window: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a local RECT; a stale handle only fails.
    unsafe { GetWindowRect(window, &mut rect) }
        .ok()
        .map(|()| rect)
}

/// Runs `work` with this thread measuring windows and screens in physical pixels, as they are
/// captured. Where Windows can't (before Windows 10 1703), nothing is done: no window is
/// made taller, so none needs its size back either.
fn in_physical_pixels(work: impl FnOnce()) {
    // SAFETY: changes this thread's awareness only, and it is restored below.
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if previous.0.is_null() {
        return;
    }
    work();
    // SAFETY: as above.
    unsafe { SetThreadDpiAwarenessContext(previous) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moving_pointer_alone_is_no_change_but_a_new_picture_is() {
        let freshness = Freshness::new();
        let mut picture = vec![40u8; 64 * 36 * 4];
        freshness.record(&picture, 64, 36);
        std::thread::sleep(Duration::from_millis(20));
        let first = Instant::now();
        // The same picture again (the pointer is drawn only after sampling).
        freshness.record(&picture, 64, 36);
        assert!(!freshness.changed_since(first));
        assert!(freshness.still_for(Instant::now()) >= Duration::from_millis(20));
        // A pixel on the sampling grid (rows 1, 3, ... 35; columns 1, 3, ... 63) changes.
        picture[(17 * 64 + 1) * 4] = 200;
        std::thread::sleep(Duration::from_millis(5));
        freshness.record(&picture, 64, 36);
        assert!(freshness.changed_since(first));
    }

    #[test]
    fn the_extra_row_goes_where_no_screen_is() {
        // Far away from any real screen: both sides are free, so it grows downward.
        let lonely = RECT {
            left: -100_000,
            top: -100_000,
            right: -97_440,
            bottom: -98_920,
        };
        assert_eq!(
            one_pixel_taller(lonely),
            RECT {
                bottom: -98_919,
                ..lonely
            }
        );
    }

    #[test]
    fn fingerprint_ignores_alpha_and_short_pictures() {
        let mut picture = vec![10u8; 32 * 18 * 4];
        let print = fingerprint(&picture, 32, 18);
        for pixel in picture.as_chunks_mut::<4>().0 {
            pixel[3] = 99;
        }
        assert_eq!(fingerprint(&picture, 32, 18), print);
        // A buffer shorter than its size says is sampled as far as it goes, without a panic.
        let _ = fingerprint(&picture[..100], 32, 18);
        let _ = fingerprint(&[], 0, 0);
    }

    /// A scripted desktop.
    struct Fake {
        still_for: Duration,
        changed: bool,
        game: Option<Game>,
        seen: Seen,
        owned: bool,
    }

    impl Default for Fake {
        fn default() -> Self {
            Self {
                still_for: STILL_FOR,
                changed: false,
                game: Some(game(1)),
                seen: Seen::Original,
                owned: true,
            }
        }
    }

    impl Look for Fake {
        fn still_for(&self, _: Instant) -> Duration {
            self.still_for
        }
        fn changed_since(&self, _: Instant) -> bool {
            self.changed
        }
        fn frozen_game(&self) -> Option<Game> {
            self.game
        }
        fn seen(&self, _: &Applied) -> Seen {
            self.seen
        }
        fn owned(&self, _: RECT) -> bool {
            self.owned
        }
    }

    fn game(window: isize) -> Game {
        Game {
            window,
            process: 7,
            thread: 8,
            // Far away from any real screen.
            screen: RECT {
                left: -100_000,
                top: -100_000,
                right: -97_440,
                bottom: -98_920,
            },
        }
    }

    fn after(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    /// Two checks that see `fake`'s game, as the share does them: the second makes it taller.
    fn grow(state: &mut State, start: Instant, at: u64, fake: &Fake) {
        assert_eq!(step(state, after(start, at), true, fake), Action::None);
        let Action::Grow { game, .. } = step(state, after(start, at + 500), true, fake) else {
            panic!("the game wasn't made taller");
        };
        state.taller = Some(Applied::new(game, after(start, at + 500)));
    }

    #[test]
    fn a_frozen_game_is_made_taller_when_two_checks_see_it() {
        let (start, mut state) = (Instant::now(), State::default());
        let fake = Fake::default();
        assert_eq!(step(&mut state, start, true, &fake), Action::None);
        assert_eq!(
            step(&mut state, after(start, 500), true, &fake),
            Action::Grow {
                game: game(1),
                previous: None
            }
        );
    }

    #[test]
    fn a_live_picture_or_no_frozen_game_changes_nothing() {
        let (start, mut state) = (Instant::now(), State::default());
        let live = Fake {
            still_for: Duration::from_millis(400),
            ..Fake::default()
        };
        for at in [0, 500, 1000] {
            assert_eq!(
                step(&mut state, after(start, at), true, &live),
                Action::None
            );
        }
        let no_game = Fake {
            game: None,
            ..Fake::default()
        };
        for at in [1500, 2000, 2500] {
            assert_eq!(
                step(&mut state, after(start, at), true, &no_game),
                Action::None
            );
        }
        // A sighting, then a live picture, then a sighting: not twice in a row.
        let fake = Fake::default();
        assert_eq!(
            step(&mut state, after(start, 3000), true, &fake),
            Action::None
        );
        assert_eq!(
            step(&mut state, after(start, 3500), true, &live),
            Action::None
        );
        assert_eq!(
            step(&mut state, after(start, 4000), true, &fake),
            Action::None
        );
    }

    #[test]
    fn a_resize_on_its_way_is_waited_for_then_counts_as_refused() {
        let (start, mut state) = (Instant::now(), State::default());
        let mut fake = Fake::default();
        grow(&mut state, start, 0, &fake);
        // Not resized yet, and still frozen: wait, and don't make it taller again meanwhile.
        for at in [1000, 1500, 2000, 3000] {
            assert_eq!(
                step(&mut state, after(start, at), true, &fake),
                Action::None
            );
            assert!(state.taller.is_some());
        }
        // Never resized at all.
        fake.still_for = Duration::ZERO;
        assert_eq!(
            step(&mut state, after(start, 3600), true, &fake),
            Action::None
        );
        assert!(state.taller.is_none());
        assert_eq!(state.refusals, [(game(1).who(), 1)]);
    }

    #[test]
    fn a_game_that_keeps_fitting_itself_is_left_alone() {
        let (start, mut state) = (Instant::now(), State::default());
        let mut fake = Fake::default();
        grow(&mut state, start, 0, &fake);
        let mut asked = 500;
        for refusal in 1..=MAX_REFUSALS {
            fake.seen = Seen::Taller;
            assert_eq!(
                step(&mut state, after(start, asked + 500), true, &fake),
                Action::None
            );
            // Back to its screen's size within a second.
            fake.seen = Seen::Original;
            assert_eq!(
                step(&mut state, after(start, asked + 1000), true, &fake),
                Action::None
            );
            assert!(state.taller.is_none());
            if refusal < MAX_REFUSALS {
                // Still frozen, so it is made taller again.
                let Action::Grow { game, .. } =
                    step(&mut state, after(start, asked + 1500), true, &fake)
                else {
                    panic!("the game wasn't made taller again");
                };
                asked += 1500;
                state.taller = Some(Applied::new(game, after(start, asked)));
            }
        }
        assert!(state.left_alone.contains(&game(1).who()));
        for at in [1500, 2000, 2500] {
            assert_eq!(
                step(&mut state, after(start, asked + at), true, &fake),
                Action::None
            );
        }
    }

    #[test]
    fn a_taller_window_that_holds_clears_its_refusals() {
        let (start, mut state) = (Instant::now(), State::default());
        state.refusals.push((game(1).who(), 2));
        let mut fake = Fake::default();
        grow(&mut state, start, 0, &fake);
        fake.seen = Seen::Taller;
        fake.changed = true;
        fake.still_for = Duration::ZERO;
        assert_eq!(
            step(&mut state, after(start, 1000), true, &fake),
            Action::None
        );
        assert_eq!(state.refusals.len(), 1);
        assert_eq!(
            step(&mut state, after(start, 4000), true, &fake),
            Action::None
        );
        assert!(state.refusals.is_empty());
        assert!(state.taller.is_some());
    }

    #[test]
    fn alt_tab_keeps_the_window_and_is_no_refusal() {
        let (start, mut state) = (Instant::now(), State::default());
        let mut fake = Fake::default();
        grow(&mut state, start, 0, &fake);
        fake.seen = Seen::Minimized;
        fake.still_for = Duration::ZERO;
        assert_eq!(
            step(&mut state, after(start, 1000), true, &fake),
            Action::None
        );
        assert!(state.taller.is_some());
        // Back from Alt-Tab: the game fitted itself to its screen again, and it may freeze
        // again, so it is made taller again.
        fake.seen = Seen::Original;
        assert_eq!(
            step(&mut state, after(start, 2000), true, &fake),
            Action::None
        );
        assert!(state.taller.is_none());
        assert!(state.refusals.is_empty());
        fake.still_for = STILL_FOR;
        grow(&mut state, start, 5000, &fake);
    }

    #[test]
    fn a_taller_window_that_doesnt_help_is_given_back_for_good() {
        let (start, mut state) = (Instant::now(), State::default());
        let mut fake = Fake::default();
        grow(&mut state, start, 0, &fake);
        fake.seen = Seen::Taller;
        assert_eq!(
            step(&mut state, after(start, 1000), true, &fake),
            Action::None
        );
        let Action::GiveUp(applied) = step(&mut state, after(start, 3500), true, &fake) else {
            panic!("the taller window wasn't given up");
        };
        assert_eq!(applied.game, game(1));
        assert!(state.taller.is_none());
        assert!(state.left_alone.contains(&game(1).who()));
        // A still picture whose screen isn't owned any more is just a still picture.
        let mut state = State::default();
        fake.seen = Seen::Original;
        grow(&mut state, start, 0, &fake);
        fake.seen = Seen::Taller;
        fake.owned = false;
        assert_eq!(
            step(&mut state, after(start, 1000), true, &fake),
            Action::None
        );
        assert_eq!(
            step(&mut state, after(start, 3500), true, &fake),
            Action::None
        );
        assert!(state.taller.is_some());
    }

    #[test]
    fn turning_the_setting_off_gives_the_size_back() {
        let (start, mut state) = (Instant::now(), State::default());
        let fake = Fake::default();
        assert_eq!(step(&mut state, start, false, &fake), Action::None);
        grow(&mut state, start, 500, &fake);
        assert!(matches!(
            step(&mut state, after(start, 1500), false, &fake),
            Action::GiveBack(_)
        ));
        assert!(state.taller.is_none());
        assert_eq!(
            step(&mut state, after(start, 2000), false, &fake),
            Action::None
        );
    }

    #[test]
    fn another_frozen_game_is_made_taller_too() {
        let (start, mut state) = (Instant::now(), State::default());
        let mut fake = Fake::default();
        grow(&mut state, start, 0, &fake);
        fake.seen = Seen::Minimized;
        fake.game = Some(game(2));
        assert_eq!(
            step(&mut state, after(start, 1000), true, &fake),
            Action::None
        );
        let Action::Grow {
            game: grown,
            previous,
        } = step(&mut state, after(start, 1500), true, &fake)
        else {
            panic!("the second game wasn't made taller");
        };
        assert_eq!(grown, game(2));
        assert_eq!(previous.map(|applied| applied.game), Some(game(1)));
    }

    #[test]
    fn a_window_resized_by_its_player_is_forgotten_without_a_refusal() {
        let (start, mut state) = (Instant::now(), State::default());
        let mut fake = Fake::default();
        grow(&mut state, start, 0, &fake);
        fake.seen = Seen::Other;
        assert_eq!(
            step(&mut state, after(start, 1000), true, &fake),
            Action::None
        );
        assert!(state.taller.is_none());
        assert!(state.refusals.is_empty());
    }
}
