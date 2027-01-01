//! Keeps a shared game's share going when it replaces its window: many games close theirs and
//! open another on the way in and out of fullscreen, and a game's launcher hands over to the
//! game itself.
use super::{audio::process_parents, cloaked, window_id};
use crate::screen::follow_key::{Game, game_key};
use std::{
    collections::HashMap,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    time::{Duration, Instant},
};
use windows::{
    core::PWSTR,
    Win32::{
        Foundation::{HANDLE, HWND},
        System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};
use windows_capture::window::Window;

/// How often the shared window is looked at (its title may change while it is shared).
const LOOK: Duration = Duration::from_secs(2);

/// What tells one application window from another.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    id: u64,
    process: u32,
    class: String,
    title: String,
    /// The installed game this program belongs to, when it is one ([`game_key`]).
    game: Game,
    /// The process that started this one (0: not known), and whether that is a program of the
    /// same game, not the desktop or a library.
    parent: u32,
    by_game: bool,
}

/// The shared window as last seen, and the windows there were then and when its share began
/// (`None`: Windows has not listed them yet, so none can be told to be new).
pub(crate) struct Followed {
    window: Seen,
    others: Option<Vec<u64>>,
    before: Option<Vec<u64>>,
    looked: Instant,
}

impl Followed {
    pub(crate) fn new(id: u64) -> Option<Self> {
        let parents = process_parents().unwrap_or_default();
        let window = look(&Window::from_raw_hwnd(usize::try_from(id).ok()? as *mut _), &parents)?;
        let others = others(&window);
        Some(Self {
            window,
            before: others.clone(),
            others,
            looked: Instant::now(),
        })
    }

    /// Whether it belongs to an installed game, whose launcher and own window follow one another.
    pub(crate) fn is_game(&self) -> bool {
        !self.window.game.is_none()
    }

    /// Looks at the window again, now and then.
    pub(crate) fn tick(&mut self) {
        if self.looked.elapsed() < LOOK {
            return;
        }
        self.looked = Instant::now();
        let handle = Window::from_raw_hwnd(self.window.id as usize as *mut _);
        if let Some(now) = look(&handle, &HashMap::new()).filter(|now| now.process == self.window.process) {
            // (The last list stands when Windows doesn't give one now.)
            self.others = others(&now).or(self.others.take());
            // Who started it stays, and may be gone by now.
            let Seen { parent, by_game, .. } = self.window;
            self.window = Seen { parent, by_game, ..now };
        }
    }

    /// The window to share now that the game's capture ended: itself if it is still there,
    /// else the one the game has just opened in its place, or the game's own window when its
    /// launcher closed.
    pub(crate) fn window(&self) -> Option<u64> {
        let parents = if self.is_game() { process_parents().unwrap_or_default() } else { HashMap::new() };
        let seen: Vec<Seen> = Window::enumerate()
            .ok()?
            .iter()
            .filter(|window| !cloaked(window))
            .filter_map(|window| look(window, &parents))
            .collect();
        successor(&self.window, self.others.as_deref(), self.before.as_deref(), &seen)
    }
}

/// The same window, or one that takes its place: of the same process, class and title and not
/// there the last time anyone looked, or of the same installed game and opened since the share
/// began (`before`: a game's window is often there a moment before its launcher closes). A
/// window that was already open (another document of the same application) is never shared by
/// itself, and neither is one of several, or any without `others`: then only the same window is.
fn successor(shared: &Seen, others: Option<&[u64]>, before: Option<&[u64]>, now: &[Seen]) -> Option<u64> {
    let same = |seen: &&Seen| seen.process == shared.process && seen.class == shared.class;
    if now.iter().filter(same).any(|seen| seen.id == shared.id) {
        return Some(shared.id);
    }
    let others = others?;
    let replacement = now
        .iter()
        .filter(same)
        .filter(|seen| seen.title == shared.title && !others.contains(&seen.id));
    if let Some(id) = only(replacement) {
        return Some(id);
    }
    let before = before?;
    let same_game = |seen: &&Seen| {
        seen.game.sure(&shared.game) || (seen.game.may_be(&shared.game) && started_together(shared, seen))
    };
    only(now.iter().filter(same_game).filter(|seen| !before.contains(&seen.id)))
}

/// Whether one of the two programs started the other, or a third of the same game both (as
/// League of Legends' does). A program that only lies in a folder beside the shared one is
/// nobody's next window.
fn started_together(shared: &Seen, seen: &Seen) -> bool {
    seen.parent == shared.process
        || shared.parent == seen.process
        || (shared.by_game && shared.parent == seen.parent)
}

/// The one candidate there is, if there is just one.
fn only<'a>(mut candidates: impl Iterator<Item = &'a Seen>) -> Option<u64> {
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first.id)
}

/// The windows there are besides this one.
fn others(shared: &Seen) -> Option<Vec<u64>> {
    let windows = Window::enumerate().ok()?;
    let others = windows.iter().map(window_id).filter(|id| *id != shared.id);
    Some(others.collect())
}

/// `window` as it is now, with who started its program as far as `parents` tells.
fn look(window: &Window, parents: &HashMap<u32, u32>) -> Option<Seen> {
    let process = process(window);
    if process == 0 {
        return None;
    }
    let game = game_of(process);
    let parent = parents.get(&process).copied().unwrap_or_default();
    Some(Seen {
        id: window_id(window),
        process,
        class: class(window),
        title: window.title().unwrap_or_default(),
        by_game: parent != 0 && !game.is_none() && game_of(parent).may_be(&game),
        game,
        parent,
    })
}

fn game_of(process: u32) -> Game {
    program_path(process).as_deref().and_then(game_key).unwrap_or_default()
}

#[allow(unsafe_code)]
fn process(window: &Window) -> u32 {
    let mut process = 0_u32;
    // SAFETY: the pointer is valid for the call; a window that is gone leaves 0.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
            HWND(window.as_raw_hwnd()),
            Some(&mut process),
        )
    };
    process
}

/// The program `process` runs, full path, or `None` when Windows won't say.
#[allow(unsafe_code)]
fn program_path(process: u32) -> Option<String> {
    // SAFETY: the call takes plain values; the handle it returns is this function's own.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process) }.ok()?;
    // SAFETY: an open handle nothing else closes; the owner closes it on every path.
    let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
    let mut buffer = [0_u16; 1024];
    let mut length = buffer.len() as u32;
    // SAFETY: the buffer's length goes with it, and the handle is open until this returns.
    let read = unsafe {
        QueryFullProcessImageNameW(
            HANDLE(process.as_raw_handle()),
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    };
    read.ok()?;
    Some(String::from_utf16_lossy(&buffer[..length as usize]))
}

#[allow(unsafe_code)]
fn class(window: &Window) -> String {
    let mut name = [0_u16; 256];
    // SAFETY: the buffer's length goes with it; a window that is gone returns 0.
    let length = unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetClassNameW(
            HWND(window.as_raw_hwnd()),
            &mut name,
        )
    };
    String::from_utf16_lossy(&name[..usize::try_from(length).unwrap_or(0)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(id: u64, process: u32, title: &str) -> Seen {
        Seen {
            id,
            process,
            class: "Game".into(),
            title: title.into(),
            game: Game::default(),
            parent: 0,
            by_game: false,
        }
    }

    #[test]
    fn no_unrelated_window_is_shared_instead() {
        let shared = seen(1, 7, "Document");
        let next = |now: &[Seen]| successor(&shared, Some(&[]), Some(&[]), now);
        // Already open, another title, another application's, or two that could be it.
        assert_eq!(successor(&shared, Some(&[2]), Some(&[2]), &[seen(2, 7, "Document")]), None);
        assert_eq!(next(&[seen(2, 7, "Private")]), None);
        assert_eq!(next(&[seen(2, 8, "Document")]), None);
        assert_eq!(next(&[seen(2, 7, "Document"), seen(3, 7, "Document")]), None);
        // The application's new window, and the same one again.
        assert_eq!(next(&[seen(2, 7, "Document")]), Some(2));
        assert_eq!(next(&[seen(2, 7, "Document"), shared.clone()]), Some(1));
    }

    #[test]
    fn a_game_s_own_window_takes_over_from_its_launcher() {
        let launcher = Seen {
            game: game_key(r"C:\Riot Games\League of Legends\LeagueClientUx.exe").unwrap(),
            ..seen(1, 7, "League of Legends")
        };
        let client = Seen {
            game: game_key(r"C:\Riot Games\League of Legends\Game\League of Legends.exe").unwrap(),
            ..seen(2, 9, "League of Legends (TM) Client")
        };
        let next = |before: &[u64], now: &[Seen]| successor(&launcher, Some(&[]), Some(before), now);
        assert_eq!(next(&[], std::slice::from_ref(&client)), Some(2));
        // Another game's window is never taken, nor one open before the share, or one of two.
        let other = Seen {
            game: game_key(r"C:\Riot Games\VALORANT\live\VALORANT.exe").unwrap(),
            ..seen(3, 10, "VALORANT")
        };
        assert_eq!(next(&[], std::slice::from_ref(&other)), None);
        assert_eq!(next(&[2], std::slice::from_ref(&client)), None);
        let second = Seen { id: 4, ..client.clone() };
        assert_eq!(next(&[], &[client.clone(), second]), None);
    }

    #[test]
    fn a_program_that_only_lies_nearby_is_never_shared_instead() {
        let program = |id: u64, process: u32, parent: u32, path: &str| Seen {
            game: game_key(path).unwrap(),
            parent,
            ..seen(id, process, path)
        };
        let next = |shared: &Seen, now: &Seen| successor(shared, Some(&[]), Some(&[]), std::slice::from_ref(now));
        // Both started from the desktop (process 5).
        let game = program(1, 7, 5, r"D:\Portable\game.exe");
        let browser = program(2, 9, 5, r"D:\Portable\Browser\browser.exe");
        assert_eq!(next(&game, &browser), None);
        assert_eq!(next(&browser, &game), None);
        // The game, started by its launcher.
        let launched = program(3, 9, 7, r"D:\Portable\bin\game.exe");
        assert_eq!(next(&game, &launched), Some(3));
    }
}
