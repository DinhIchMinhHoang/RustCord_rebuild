// RustCord's own (MIT OR Apache-2.0, like the rest of this crate), written for Discord's media
// servers after WebRTC's pacer and packet history. See crates/voice/NOTICE.md.
//! Sends one video (a share or a camera): in the rhythm the connection can take, repeating
//! what got lost, and numbering every packet so the media server can report when it arrived.
use crate::{
    congestion::Bandwidth,
    crypto::{Feedback, RTX_PAYLOAD_TYPE},
    video::{Packet, TRANSPORT_OVERHEAD},
};
use std::{collections::VecDeque, time::Duration};
use tokio::time::Instant;

/// libwebrtc's default: the pacer drains at 2.5x the estimate, so an average picture leaves
/// in well under its frame interval while keyframes still avoid a line-rate burst.
const PACING_FACTOR: f64 = 2.5;
/// A picture leaves within this time, even if the estimate says otherwise.
const LONGEST: f64 = 2.0;
/// Longest sleep the pacer accounts for. A coarse OS timer (Windows' 15.6 ms default tick)
/// or a delayed task sends proportionally more on its next wake instead of losing frames.
const MAX_CATCH_UP: Duration = Duration::from_millis(100);
/// What may leave at once after a pause.
const BURST: f64 = 4.0 * 1200.0;
/// Address and port of every datagram (IPv4 and UDP), which count against the connection.
const DATAGRAM: usize = 28;
/// Of what the connection carries, the most that goes into repeating lost packets.
const MAX_REPAIRS: f64 = 0.5;
/// Of what is sent, the share that is video and not headers.
const PAYLOAD_SHARE: f64 = 0.93;

/// Packets kept for repairs: this long, and this many bytes.
const HISTORY_AGE: Duration = Duration::from_secs(2);
const HISTORY_BYTES: usize = 4 * 1024 * 1024;
const HISTORY_PACKETS: usize = 8192;

/// Two keyframes on request are at least this far apart.
const KEYFRAME_INTERVAL: Duration = Duration::from_millis(500);

/// One packet to encrypt and send.
pub(crate) struct Outgoing<'a> {
    pub header: [u8; 12],
    /// The body of its header extensions.
    pub extension: [u8; EXTENSION],
    /// A repeated packet's own number (RFC 4588).
    pub original: Option<u16>,
    pub payload: &'a [u8],
}
/// Two one-byte-header elements (RFC 8285), with Discord's numbers for them: when the packet
/// was sent (3), and its number among everything on this connection (5).
pub(crate) const EXTENSION: usize = 8;

struct Kept {
    packet: Packet,
    at: Instant,
    repeated: Option<Instant>,
    wanted: bool,
}

/// The latest packets, already end-to-end encrypted. Their numbers follow each other.
#[derive(Default)]
struct History {
    packets: VecDeque<Kept>,
    bytes: usize,
    wanted: VecDeque<u16>,
    filler: usize,
}
impl History {
    fn sequence(packet: &Packet) -> u16 {
        u16::from_be_bytes([packet.header[2], packet.header[3]])
    }
    fn clear(&mut self) {
        *self = Self::default();
    }
    fn forget_first(&mut self) {
        if let Some(kept) = self.packets.pop_front() {
            self.bytes -= kept.packet.payload.len();
        }
    }
    fn expire(&mut self, now: Instant) {
        while self.packets.front().is_some_and(|kept| now.duration_since(kept.at) >= HISTORY_AGE) {
            self.forget_first();
        }
        if self.packets.is_empty() {
            self.wanted.clear();
        }
    }
    fn keep(&mut self, packet: Packet, now: Instant) {
        while self.bytes + packet.payload.len() > HISTORY_BYTES || self.packets.len() >= HISTORY_PACKETS {
            self.forget_first();
        }
        self.bytes += packet.payload.len();
        self.packets.push_back(Kept { packet, at: now, repeated: None, wanted: false });
        self.filler = 0;
    }
    fn index(&self, sequence: u16) -> Option<usize> {
        let first = Self::sequence(&self.packets.front()?.packet);
        Some(usize::from(sequence.wrapping_sub(first))).filter(|index| *index < self.packets.len())
    }
    fn request(&mut self, sequences: &[u16], round_trip: Duration, now: Instant) {
        for &sequence in sequences {
            let Some(index) = self.index(sequence) else { continue };
            let kept = &mut self.packets[index];
            // The last repeat is still on its way.
            let waiting = kept.repeated.is_some_and(|at| now.duration_since(at) < round_trip);
            if !kept.wanted && !waiting {
                kept.wanted = true;
                self.wanted.push_back(sequence);
            }
        }
    }
    fn repair(&mut self, now: Instant) -> Option<usize> {
        while let Some(sequence) = self.wanted.pop_front() {
            if let Some(index) = self.index(sequence) {
                let kept = &mut self.packets[index];
                kept.wanted = false;
                kept.repeated = Some(now);
                return Some(index);
            }
        }
        None
    }
    /// Something to fill a burst with: the last few packets once more, which is also what
    /// helps most if one of them got lost.
    fn filler(&mut self) -> Option<usize> {
        let count = self.packets.len().min(16);
        let index = self.packets.len().checked_sub(1 + self.filler % count.max(1))?;
        self.filler += 1;
        Some(index)
    }
}

/// What the encoder is asked for, in bits per second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    pub minimum: u32,
    pub start: u32,
    pub maximum: u32,
}

pub(crate) struct VideoSender {
    started: Instant,
    limits: Limits,
    rtx: u32,
    rtx_sequence: u16,
    /// The picture being sent, and the bits per second it takes to be out within `LONGEST`.
    picture: VecDeque<Packet>,
    hurry: f64,
    keyframe: bool,
    history: History,
    bandwidth: Bandwidth,
    /// Bytes that may leave now; below zero, the pause until the next packet.
    credit: f64,
    repair_credit: f64,
    refilled: Instant,
    progress: Instant,
    /// Bits per second spent on repairs lately.
    repairs: f64,
    repaired: usize,
    ticked: Instant,
    /// What the encoder was told last.
    target: u32,
    told: Instant,
    next_keyframe: Instant,
}
impl VideoSender {
    pub fn new(limits: Limits, now: Instant) -> Result<Self, &'static str> {
        let mut random = [0; 2];
        getrandom::fill(&mut random).map_err(|_| "Video random initialization failed")?;
        Ok(Self {
            started: now,
            limits,
            rtx: 0,
            rtx_sequence: u16::from_be_bytes(random),
            picture: VecDeque::new(),
            hurry: 0.0,
            keyframe: false,
            history: History::default(),
            bandwidth: Bandwidth::new(limits.minimum, (f64::from(limits.start) / PAYLOAD_SHARE) as u32, wire(limits.maximum), now),
            credit: BURST,
            repair_credit: 0.0,
            refilled: now,
            progress: now,
            repairs: 0.0,
            repaired: 0,
            ticked: now,
            target: limits.start,
            told: now,
            next_keyframe: now,
        })
    }
    /// Where repeated packets go; zero if the server gave no place for them.
    pub fn repair_with(&mut self, ssrc: u32) {
        self.rtx = ssrc;
    }
    pub fn set_round_trip(&mut self, round_trip: Duration) {
        self.bandwidth.set_round_trip(round_trip);
    }
    /// What the encoder is to aim for now.
    pub fn target(&self) -> u32 {
        self.target
    }
    /// Another quality, or viewers that need less: the connection is still what it was.
    pub fn set_limits(&mut self, limits: Limits, now: Instant) {
        if limits == self.limits {
            return;
        }
        self.limits = limits;
        self.bandwidth.set_maximum(wire(limits.maximum));
        self.tell(self.wanted_target(), now);
    }
    /// Nothing encrypted before may leave any more.
    pub fn clear(&mut self) {
        self.picture.clear();
        self.hurry = 0.0;
        self.keyframe = false;
        self.history.clear();
        self.bandwidth.stop_probe();
    }
    /// The last picture is out: the next one can come.
    pub fn is_empty(&self) -> bool {
        self.picture.is_empty()
    }
    /// The picture that just left (or is leaving) is a keyframe.
    pub fn sends_keyframe(&self) -> bool {
        self.keyframe
    }
    /// Nothing got out for so long that the picture is of no use.
    pub fn stale(&self, now: Instant) -> bool {
        !self.is_empty() && now.duration_since(self.progress) >= Duration::from_millis(500)
    }
    pub fn queue(&mut self, picture: Vec<Packet>, keyframe: bool, now: Instant) {
        // Idle time is not banked into a burst; only the small initial allowance carries over.
        self.refill(now);
        self.credit = self.credit.min(BURST);
        self.progress = now;
        self.keyframe = keyframe;
        self.hurry = picture.iter().map(size).sum::<usize>() as f64 * 8.0 / LONGEST;
        self.picture = picture.into();
        self.bandwidth.picture(now);
        if self.bandwidth.probing().is_some() {
            self.credit = self.credit.min(0.0);
        }
    }

    /// Bytes per second that may leave.
    fn pace(&self) -> f64 {
        self.bandwidth.probing().unwrap_or_else(|| {
            (self.bandwidth.estimate().max(f64::from(self.limits.minimum)) * PACING_FACTOR).max(self.hurry)
        }) / 8.0
    }
    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.refilled).min(MAX_CATCH_UP).as_secs_f64();
        self.refilled = now;
        let pace = self.pace();
        // Keep a 5 ms bucket on precise timers; a longer wake may spend what it accrued.
        let limit = (pace * 0.005).max(BURST).max(pace * elapsed);
        // (What was accrued then is still there for the packet after the next.)
        self.credit = self.credit.max((self.credit + pace * elapsed).min(limit));
        // Repairs may take up half of the connection, a tenth of a second's worth at once.
        let estimate = self.bandwidth.estimate() / 8.0;
        self.repair_credit = (self.repair_credit + estimate * MAX_REPAIRS * elapsed).min((estimate * 0.1).max(BURST));
    }
    /// When to call `next` again; none while there is nothing to send.
    pub fn due(&self) -> Option<Instant> {
        let repairs = self.rtx != 0 && !self.history.wanted.is_empty();
        if self.picture.is_empty() && !repairs && self.bandwidth.probing().is_none() {
            return None;
        }
        let mut wait = -self.credit / self.pace();
        if self.picture.is_empty() && self.bandwidth.probing().is_none() {
            wait = wait.max(-self.repair_credit * 8.0 / MAX_REPAIRS / self.bandwidth.estimate());
        }
        if wait <= 0.0 {
            return Some(self.refilled);
        }
        // (Not less than a timer can do.)
        Some(self.refilled + Duration::from_secs_f64(wait.clamp(0.001, 0.1)))
    }
    /// The next packet that may leave now. Call it until nothing comes any more.
    pub fn next(&mut self, now: Instant) -> Option<Outgoing<'_>> {
        self.refill(now);
        if self.credit < 0.0 {
            return None;
        }
        let repair = if self.rtx != 0 && self.repair_credit >= 0.0 { self.history.repair(now) } else { None };
        let (index, repeated) = if let Some(index) = repair {
            let bytes = size(&self.history.packets[index].packet);
            self.repair_credit -= bytes as f64;
            self.repaired += bytes;
            (index, true)
        } else if let Some(packet) = self.picture.pop_front() {
            self.progress = now;
            if self.picture.is_empty() {
                self.hurry = 0.0;
                if self.keyframe {
                    // Requests from before it arrived are answered by it.
                    let answered = now + self.bandwidth.round_trip() + Duration::from_millis(100);
                    self.next_keyframe = self.next_keyframe.max(answered);
                }
            }
            self.history.keep(packet, now);
            (self.history.packets.len() - 1, false)
        } else if self.bandwidth.probing().is_some() {
            match self.history.filler().filter(|_| self.rtx != 0) {
                Some(index) => (index, true),
                None => {
                    self.bandwidth.stop_probe();
                    return None;
                }
            }
        } else {
            return None;
        };
        let packet = &self.history.packets[index].packet;
        let bytes = size(packet);
        self.credit -= bytes as f64;
        let number = self.bandwidth.send(bytes, !repeated, now);
        let mut header = packet.header;
        header[0] |= 0x10; // Has header extensions.
        let mut original = None;
        if repeated {
            original = Some(History::sequence(packet));
            header[1] = (header[1] & 0x80) | RTX_PAYLOAD_TYPE;
            header[2..4].copy_from_slice(&self.rtx_sequence.to_be_bytes());
            header[8..12].copy_from_slice(&self.rtx.to_be_bytes());
            self.rtx_sequence = self.rtx_sequence.wrapping_add(1);
        }
        // 24 bits of seconds, 18 of them after the point.
        let sent = ((now - self.started).as_micros() << 18) / 1_000_000;
        let [.., high, middle, low] = (sent as u32).to_be_bytes();
        let [first, second] = number.to_be_bytes();
        Some(Outgoing {
            header,
            extension: [0x32, high, middle, low, 0x51, first, second, 0],
            original,
            payload: &packet.payload,
        })
    }

    /// What the media server says about the video. True if it needs a keyframe.
    pub fn feedback(&mut self, feedback: &Feedback, now: Instant) -> bool {
        for report in &feedback.arrivals {
            self.bandwidth.report(report, now);
        }
        if let Some(limit) = feedback.bitrate {
            self.bandwidth.limited(limit, now);
        }
        if let Some(loss) = feedback.loss {
            self.bandwidth.lost(loss, now);
        }
        self.history.expire(now);
        if self.rtx != 0 {
            self.history.request(&feedback.nacks, self.bandwidth.round_trip(), now);
        }
        // Without a way to repeat packets, a lost one can only be made up for by a keyframe.
        let wanted = feedback.keyframe || (self.rtx == 0 && !feedback.nacks.is_empty());
        // One that is still on its way answers this request too.
        if !wanted || now < self.next_keyframe || (self.keyframe && !self.is_empty()) {
            return false;
        }
        self.next_keyframe = now + KEYFRAME_INTERVAL;
        true
    }

    fn wanted_target(&self) -> u32 {
        // Repairs use up part of the connection, but never leave the video without any.
        let repairs = self.repairs.min(self.bandwidth.estimate() * MAX_REPAIRS);
        let video = (self.bandwidth.estimate() - repairs) * PAYLOAD_SHARE;
        (video as u32).clamp(self.limits.minimum, self.limits.maximum)
    }
    fn tell(&mut self, target: u32, now: Instant) {
        self.target = target;
        self.told = now;
    }
    /// The encoder's new target, when it changed enough to matter. Call it regularly.
    pub fn tick(&mut self, now: Instant) -> Option<u32> {
        self.history.expire(now);
        self.bandwidth.tick(now);
        let elapsed = now.saturating_duration_since(self.ticked).as_secs_f64();
        if elapsed >= 0.2 {
            self.ticked = now;
            let spent = std::mem::take(&mut self.repaired) as f64 * 8.0 / elapsed;
            self.repairs += (spent - self.repairs) * (elapsed / 1.0).min(1.0);
        }
        let target = self.wanted_target();
        let change = f64::from(target) / f64::from(self.target.max(1));
        let since = now.saturating_duration_since(self.told);
        let fits = target == self.limits.maximum || target == self.limits.minimum;
        let due = if change < 0.95 {
            since >= Duration::from_millis(100)
        } else {
            (change > 1.05 || (fits && change != 1.0)) && since >= Duration::from_millis(300)
        };
        if !due {
            return None;
        }
        log::debug!("video: {} -> {} kbit/s (estimate {:.0}, repairs {:.0})", self.target / 1000, target / 1000, self.bandwidth.estimate() / 1000.0, self.repairs / 1000.0);
        self.tell(target, now);
        Some(target)
    }
}

/// A packet's size on the way to the server.
fn size(packet: &Packet) -> usize {
    packet.header.len() + 4 + EXTENSION + packet.payload.len() + TRANSPORT_OVERHEAD + DATAGRAM
}
/// What a video of this rate may take up at most, headers and some repairs included.
fn wire(video: u32) -> u32 {
    (f64::from(video) / PAYLOAD_SHARE * 1.08) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        crypto::{Arrivals, H264_PAYLOAD_TYPE},
    };
    use std::collections::BTreeMap;

    const MIN_BIT_RATE: u32 = 150_000;

    const SHARE: Limits = Limits { minimum: 250_000, start: 2_000_000, maximum: 9_000_000 };

    /// The same rolls every time.
    struct Dice(u64);
    impl Dice {
        fn roll(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1_u64 << 53) as f64
        }
    }

    /// The way to the media server: a queue that empties at `capacity`, packets that don't fit
    /// into it or that a poor radio link swallows, and the time a packet travels.
    #[derive(Clone, Copy, Debug)]
    struct Link {
        capacity: f64,
        buffer: Duration,
        delay: Duration,
        jitter: Duration,
        loss: f64,
    }
    const FAST: Link = Link {
        capacity: 20e6,
        buffer: Duration::from_millis(200),
        delay: Duration::from_millis(20),
        jitter: Duration::from_millis(2),
        loss: 0.0,
    };

    /// A share over such a link, in virtual time.
    struct Share {
        sender: VideoSender,
        link: Link,
        /// Whether the server reports when each packet arrived, and how many got lost.
        reports: bool,
        losses: bool,
        /// Whether the shared picture changes much; a still one takes hardly any bits.
        motion: bool,
        fps: u32,
        step: Duration,
        dice: Dice,
        now: Instant,
        start: Instant,
        /// When the link's queue is empty again.
        free: Instant,
        sequence: u16,
        next_picture: Instant,
        keyframe: bool,
        /// Everything sent, by transport number: when it arrives.
        sent: Vec<Option<Instant>>,
        reported: usize,
        next_report: Instant,
        next_receiver_report: Instant,
        /// What travels to the server (number, size, whether it is a repeat) and back.
        coming: Vec<(Instant, u64, usize, bool)>,
        last_arrival: Instant,
        feedback: Vec<(Instant, Feedback)>,
        highest: Option<u64>,
        missing: BTreeMap<u64, (Instant, Option<Instant>)>,
        /// Lost and received since the last receiver report.
        counted: (u32, u32),
        measured: Measured,
        drop_next: u32,
    }
    #[derive(Clone, Copy, Default, Debug)]
    struct Measured {
        /// Bits of video that arrived, without repeats.
        video: f64,
        sent: f64,
        pictures: u32,
        skipped: u32,
        keyframes: u32,
        lost: u32,
        unrepaired: u32,
        waited: f64,
        longest: f64,
        packets: u32,
        targets: f64,
        ticks: u32,
        seconds: f64,
    }
    impl Measured {
        fn rate(&self) -> f64 {
            self.video / self.seconds
        }
        fn target(&self) -> f64 {
            self.targets / f64::from(self.ticks)
        }
        /// Average time in the queue, in ms.
        fn wait(&self) -> f64 {
            self.waited / f64::from(self.packets)
        }
    }
    impl Share {
        fn new(link: Link, limits: Limits) -> Self {
            let now = Instant::now();
            let mut sender = VideoSender::new(limits, now).unwrap();
            sender.repair_with(9);
            sender.set_round_trip(link.delay * 2);
            Self {
                sender,
                link,
                reports: true,
                losses: true,
                motion: true,
                fps: 60,
                step: Duration::from_millis(1),
                dice: Dice(0x1234_5678_9abc_def1),
                now,
                start: now,
                free: now,
                sequence: 65_000,
                next_picture: now,
                keyframe: true,
                sent: Vec::new(),
                reported: 0,
                next_report: now,
                next_receiver_report: now,
                coming: Vec::new(),
                last_arrival: now,
                feedback: Vec::new(),
                highest: None,
                missing: BTreeMap::new(),
                counted: (0, 0),
                measured: Measured::default(),
                drop_next: 0,
            }
        }
        fn encode(&mut self) {
            if self.now < self.next_picture {
                return;
            }
            self.next_picture += Duration::from_secs(1) / self.fps;
            if !self.sender.is_empty() {
                // Nothing is encoded while the last picture is still leaving.
                self.measured.skipped += 1;
                return;
            }
            let average = f64::from(self.sender.target()) / 8.0 / f64::from(self.fps);
            let mut bytes = average * (0.6 + 0.8 * self.dice.roll());
            if !self.motion {
                bytes = bytes.min(600.0);
            }
            let keyframe = std::mem::take(&mut self.keyframe);
            if keyframe {
                bytes = (average * 6.0).max(30_000.0);
                self.measured.keyframes += 1;
            }
            let mut left = bytes as usize;
            let mut packets = Vec::new();
            while left > 0 {
                let mut header = [0; 12];
                header[0] = 0x80;
                header[1] = H264_PAYLOAD_TYPE;
                header[2..4].copy_from_slice(&self.sequence.to_be_bytes());
                self.sequence = self.sequence.wrapping_add(1);
                let payload = vec![0; left.min(1150)];
                left -= payload.len();
                packets.push(Packet { header, payload });
            }
            self.measured.pictures += 1;
            self.sender.queue(packets, keyframe, self.now);
        }
        fn transmit(&mut self) {
            if self.sender.due().is_none_or(|due| due > self.now) {
                return;
            }
            while let Some(packet) = self.sender.next(self.now) {
                let number = u16::from_be_bytes([packet.extension[5], packet.extension[6]]);
                assert_eq!(number, self.sent.len() as u16, "every packet has the next number");
                let sequence = match packet.original {
                    Some(original) => original,
                    None => u16::from_be_bytes([packet.header[2], packet.header[3]]),
                };
                let bytes = packet.payload.len() + 12 + 4 + EXTENSION + TRANSPORT_OVERHEAD + DATAGRAM;
                let repeated = packet.original.is_some();
                assert_eq!(repeated, packet.header[1] & 0x7f == RTX_PAYLOAD_TYPE);
                let highest = self.highest.unwrap_or(65_000);
                let ahead = i64::from(sequence.wrapping_sub(highest as u16) as i16);
                let sequence = highest.checked_add_signed(ahead).unwrap();
                let begins = self.free.max(self.now);
                let waits = begins - self.now;
                self.measured.packets += 1;
                self.measured.sent += bytes as f64 * 8.0;
                let mut lost = waits > self.link.buffer || self.dice.roll() < self.link.loss;
                if self.drop_next > 0 && !repeated {
                    self.drop_next -= 1;
                    lost = true;
                }
                if waits <= self.link.buffer {
                    self.free = begins + Duration::from_secs_f64(bytes as f64 * 8.0 / self.link.capacity);
                    let waited = waits.as_secs_f64() * 1000.0;
                    self.measured.waited += waited;
                    self.measured.longest = self.measured.longest.max(waited);
                }
                if lost {
                    self.measured.lost += 1;
                    self.sent.push(None);
                    continue;
                }
                // One in a thousand is overtaken by those behind it.
                let mut arrives = self.free + self.link.delay + self.link.jitter.mul_f64(self.dice.roll());
                if self.dice.roll() < 0.001 {
                    arrives += Duration::from_millis(5);
                } else {
                    arrives = arrives.max(self.last_arrival);
                    self.last_arrival = arrives;
                }
                self.sent.push(Some(arrives));
                self.coming.push((arrives, sequence, packet.payload.len(), repeated));
            }
        }
        fn receive(&mut self) {
            let now = self.now;
            let mut arrived: Vec<_> = self.coming.extract_if(.., |(at, ..)| *at <= now).collect();
            arrived.sort_by_key(|(at, ..)| *at);
            for (_, sequence, bytes, repeated) in arrived {
                let new = match self.highest {
                    Some(highest) if sequence <= highest => self.missing.remove(&sequence).is_some(),
                    highest => {
                        for lost in highest.map_or(sequence, |highest| highest + 1)..sequence {
                            self.missing.insert(lost, (now, None));
                        }
                        self.highest = Some(sequence);
                        true
                    }
                };
                if new {
                    self.measured.video += bytes as f64 * 8.0;
                }
                if !repeated {
                    self.counted.1 += 1;
                }
            }
            let back = now + self.link.delay;
            // Ask for what is missing once per round trip, and for a keyframe in the end.
            let round_trip = self.link.delay * 2 + Duration::from_millis(10);
            let mut wanted = Vec::new();
            let mut given_up = false;
            for (&sequence, (since, asked)) in &mut self.missing {
                if now - *since > Duration::from_millis(1200) {
                    given_up = true;
                } else if asked.is_none_or(|at| now - at >= round_trip) {
                    self.counted.0 += u32::from(asked.is_none());
                    *asked = Some(now);
                    wanted.push(sequence as u16);
                }
            }
            if given_up {
                self.measured.unrepaired += self.missing.len() as u32;
                self.missing.clear();
            }
            if given_up || !wanted.is_empty() {
                self.feedback.push((back, Feedback { keyframe: given_up, nacks: wanted, ..Feedback::default() }));
            }
            if now >= self.next_report && self.reports {
                self.next_report = now + Duration::from_millis(50 + (self.dice.roll() * 50.0) as u64);
                let newest = self.sent.iter().rposition(|at| at.is_some_and(|at| at <= now));
                if let Some(newest) = newest.filter(|newest| *newest >= self.reported) {
                    // The server's clock is its own, and wraps around after two seconds.
                    let clock = |at: Instant| (at - self.start).as_micros() as i64 + 0xffff_ffe0 * 64_000;
                    let covered = &self.sent[self.reported..=newest];
                    let first = covered.iter().flatten().min().map(|at| clock(*at) / 64_000).unwrap();
                    let arrivals = covered
                        .iter()
                        .map(|at| at.filter(|at| *at <= now).map(|at| ((clock(at) - first * 64_000) / 250) as i32))
                        .collect();
                    let report = Arrivals { base: self.reported as u16, reference: first as u32 & 0xff_ffff, arrivals };
                    self.reported = newest + 1;
                    self.feedback.push((back, Feedback { arrivals: vec![report], ..Feedback::default() }));
                }
            }
            if now >= self.next_receiver_report {
                self.next_receiver_report = now + Duration::from_secs(1);
                let (lost, received) = std::mem::take(&mut self.counted);
                let loss = (256 * lost).checked_div(lost + received).unwrap_or(0).min(255) as u8;
                let loss = self.losses.then_some(loss);
                let report = Feedback { loss, bitrate: Some(10_000_000), ..Feedback::default() };
                self.feedback.push((back, report));
            }
        }
        /// The share goes on for this long.
        fn run(&mut self, seconds: f64) -> Measured {
            self.measured = Measured { seconds, ..Measured::default() };
            let end = self.now + Duration::from_secs_f64(seconds);
            while self.now < end {
                self.now += self.step;
                let now = self.now;
                self.encode();
                self.transmit();
                self.receive();
                for (_, feedback) in self.feedback.extract_if(.., |(at, _)| *at <= now) {
                    self.keyframe |= self.sender.feedback(&feedback, now);
                }
                self.sender.tick(now);
                self.measured.ticks += 1;
                self.measured.targets += f64::from(self.sender.target());
            }
            self.measured
        }
    }

    /// Whatever the connection is like, most of it is used, without a long queue.
    #[test]
    fn every_connection_is_used_well() {
        let mut worst = [1.0_f64; 2];
        for (capacity, loss, (delay, jitter), buffer) in [0.8e6, 2.5e6, 6e6].into_iter().flat_map(|capacity| {
            [0.0, 0.05].into_iter().flat_map(move |loss| {
                [(10, 2), (40, 15), (120, 4)]
                    .into_iter()
                    .flat_map(move |way| [60, 400].map(|buffer| (capacity, loss, way, buffer)))
            })
        }) {
            let link = Link {
                capacity,
                loss,
                delay: Duration::from_millis(delay),
                jitter: Duration::from_millis(jitter),
                buffer: Duration::from_millis(buffer),
            };
            for reports in [true, false] {
                let mut share = Share::new(link, SHARE);
                share.reports = reports;
                share.run(20.0);
                let after = share.run(20.0);
                let share = after.rate() / (capacity * PAYLOAD_SHARE * (1.0 - loss));
                worst[usize::from(reports)] = worst[usize::from(reports)].min(share);
                let what = format!("{link:?}, reports {reports}: {after:?}");
                if reports {
                    assert!(share > 0.5 && after.wait() < 50.0 && after.unrepaired == 0, "{what}");
                } else {
                    assert!(share > 0.33 && after.lost * 3 < after.packets, "{what}");
                }
            }
        }
        println!("at least {:.0} % used, {:.0} % without reports", worst[1] * 100.0, worst[0] * 100.0);
    }

    #[test]
    fn a_fast_connection_gets_the_best_quality_within_seconds() {
        let mut share = Share::new(FAST, SHARE);
        share.run(4.0);
        let after = share.run(10.0);
        assert!(after.target() > 8_900_000.0, "{after:?}");
        assert!(after.wait() < 20.0 && after.unrepaired == 0, "{after:?}");
        assert!(after.skipped < 10, "{after:?}");
    }

    #[test]
    fn a_slow_connection_is_used_without_filling_its_queue() {
        let link = Link { capacity: 2e6, buffer: Duration::from_millis(300), ..FAST };
        let mut share = Share::new(link, SHARE);
        share.run(10.0);
        let after = share.run(60.0);
        assert!((1_200_000.0..1_950_000.0).contains(&after.rate()), "{after:?}");
        assert!(after.wait() < 80.0, "{after:?}");
        assert!(after.unrepaired == 0 && after.lost * 50 < after.packets, "{after:?}");
    }

    #[test]
    fn steady_loss_does_not_keep_a_share_blurry() {
        for loss in [0.01, 0.03, 0.05, 0.08] {
            let mut share = Share::new(Link { loss, ..FAST }, SHARE);
            share.run(30.0);
            let after = share.run(30.0);
            assert!(after.target() > 7_000_000.0, "{loss}: {after:?}");
            assert!(after.unrepaired < 20, "{loss}: {after:?}");
        }
    }

    /// What was reported: after 149 packets got lost at once, and with 3 to 10 % lost all the
    /// time from then on, a share stayed at 200 kbit/s for hours.
    #[test]
    fn a_share_recovers_from_a_burst_of_loss() {
        let mut share = Share::new(FAST, SHARE);
        share.run(10.0);
        share.drop_next = 149;
        share.link.loss = 0.05;
        share.run(25.0);
        let after = share.run(20.0);
        assert!(after.target() > 7_000_000.0, "{after:?}");
    }

    #[test]
    fn a_share_follows_the_connection_down_and_up() {
        let mut share = Share::new(Link { capacity: 12e6, ..FAST }, SHARE);
        share.run(10.0);
        share.link.capacity = 1.5e6;
        share.run(5.0);
        let slow = share.run(20.0);
        assert!((800_000.0..1_500_000.0).contains(&slow.rate()), "{slow:?}");
        assert!(slow.wait() < 100.0, "{slow:?}");
        share.link.capacity = 12e6;
        share.run(15.0);
        let fast = share.run(10.0);
        assert!(fast.target() > 8_000_000.0, "{fast:?}");
    }

    #[test]
    fn without_reports_about_each_packet_losses_decide() {
        let mut share = Share::new(FAST, SHARE);
        share.reports = false;
        share.run(20.0);
        let after = share.run(10.0);
        assert!(after.target() > 8_000_000.0, "{after:?}");
        let mut share = Share::new(Link { capacity: 2e6, ..FAST }, SHARE);
        share.reports = false;
        share.run(30.0);
        let after = share.run(60.0);
        assert!((900_000.0..2_000_000.0).contains(&after.rate()), "{after:?}");
        let mut share = Share::new(Link { loss: 0.05, ..FAST }, SHARE);
        share.reports = false;
        share.run(60.0);
        let after = share.run(20.0);
        assert!(after.target() > 5_000_000.0, "{after:?}");
    }

    #[test]
    fn the_server_s_limit_alone_is_enough_to_go_by() {
        let mut share = Share::new(FAST, SHARE);
        (share.reports, share.losses) = (false, false);
        share.run(20.0);
        let after = share.run(10.0);
        assert!(after.target() > 8_000_000.0, "{after:?}");
    }

    /// However little the connection seems to carry, and however large the picture is.
    #[test]
    fn a_large_picture_is_out_within_two_seconds() {
        let start = Instant::now();
        let mut sender = VideoSender::new(Limits { start: 250_000, ..SHARE }, start).unwrap();
        let packets = (0..1500_u16).map(|number| {
            let mut header = [0; 12];
            header[2..4].copy_from_slice(&number.to_be_bytes());
            Packet { header, payload: vec![0; 1150] }
        });
        sender.queue(packets.collect(), true, start);
        let mut now = start;
        let mut half = None;
        for sent in 1..=1500 {
            while sender.next(now).is_none() {
                now = sender.due().unwrap().max(now + Duration::from_micros(1));
            }
            if sent == 750 {
                half = Some(now - start);
            }
        }
        assert!(sender.is_empty() && now - start <= Duration::from_millis(2050), "{:?}", now - start);
        // At one steady pace, not ever slower.
        let half = half.unwrap().as_secs_f64() / (now - start).as_secs_f64();
        assert!((0.45..0.55).contains(&half), "{half}");
        // What follows goes at the connection's own pace again.
        assert_eq!(sender.pace() * 8.0, sender.bandwidth.estimate() * PACING_FACTOR);
    }

    #[test]
    fn a_still_picture_does_not_lower_what_follows() {
        let mut share = Share::new(FAST, SHARE);
        share.motion = false;
        share.run(60.0);
        share.motion = true;
        share.run(1.0);
        let after = share.run(5.0);
        assert!(after.target() > 7_000_000.0, "{after:?}");
        assert!(after.unrepaired == 0, "{after:?}");
    }

    #[test]
    fn a_coarse_timer_is_enough() {
        let mut share = Share::new(FAST, SHARE);
        share.step = Duration::from_micros(15_600);
        share.fps = 30;
        share.run(6.0);
        let after = share.run(20.0);
        assert!(after.target() > 8_000_000.0 && after.rate() > 7_000_000.0, "{after:?}");
    }

    #[test]
    fn a_camera_starts_small_and_stays_within_its_limits() {
        let limits = Limits { minimum: MIN_BIT_RATE, start: 1_250_000, maximum: 2_500_000 };
        let mut share = Share::new(FAST, limits);
        share.fps = 30;
        let start = share.run(3.0);
        assert!(start.target() <= 2_500_000.0);
        let after = share.run(10.0);
        assert!(after.target() > 2_490_000.0 && after.rate() < 3_000_000.0, "{after:?}");
        // The viewers made the picture small.
        share.sender.set_limits(Limits { maximum: 600_000, ..limits }, share.now);
        assert_eq!(share.sender.target(), 600_000);
        let small = share.run(5.0);
        assert!(small.rate() < 750_000.0, "{small:?}");
        share.sender.set_limits(limits, share.now);
        share.run(6.0);
        let after = share.run(5.0);
        assert!(after.target() > 2_400_000.0, "{after:?}");
    }
}
