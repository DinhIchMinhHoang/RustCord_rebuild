// RustCord's own (MIT OR Apache-2.0, like the rest of this crate). See crates/voice/NOTICE.md.
//! How much video the connection to the media server can carry, worked out the way WebRTC does,
//! which Discord's own apps send with: from when each packet arrived (a growing delay means a
//! queue is filling up somewhere), from how many got lost, and from short bursts that try a
//! higher rate. Without arrival reports, from the losses and the server's own limit alone.
use crate::crypto::Arrivals;
use std::{collections::VecDeque, time::Duration};
use tokio::time::Instant;

/// Packets sent this close together are looked at as one.
const GROUP: Duration = Duration::from_millis(5);
/// Groups the delay's trend is measured over.
const TREND: usize = 20;
/// The rate the server received at is measured over this long.
const THROUGHPUT: i64 = 500_000;
/// Of what the server received, sent at most after its queue filled up: lets it drain.
const BACK_OFF: f64 = 0.85;
/// Growth per second while nothing speaks against it, and far below the rate that was too
/// much the last time (only where no reports about each packet show more).
const GROWTH: f64 = 0.08;
const FAST_GROWTH: f64 = 0.4;
/// Loss up to this much is no reason to stop growing, and more than `HIGH_LOSS` one to slow down.
const LOW_LOSS: f64 = 0.02;
const HIGH_LOSS: f64 = 0.10;
/// The most loss that is taken for the connection's own, whatever is sent over it.
const MAX_USUAL_LOSS: f64 = 0.3;
/// A rate is lowered to this share of it, or to what got through, to see whether the loss
/// goes away.
const TRIAL: f64 = 0.8;
/// How long loss may stop the growth before that is tried.
const PATIENCE: Duration = Duration::from_secs(3);
/// A burst at a higher rate: at least this long, and this many packets.
const PROBE: Duration = Duration::from_millis(15);
const PROBE_PACKETS: u32 = 5;
const PROBE_INTERVAL: Duration = Duration::from_secs(5);
/// Reports and limits older than this count for nothing.
const FRESH: Duration = Duration::from_secs(5);
/// Numbers remembered for the reports; more than two seconds at any rate sent here.
const HISTORY: usize = 8192;

struct Sent {
    at: Instant,
    bytes: u32,
    /// Part of the video itself. Whether repairs and filling arrive doesn't count as loss.
    media: bool,
    probe: Option<u16>,
    arrived: bool,
    counted_lost: bool,
}

/// A packet the server reported: when it was sent, and when it arrived on the server's clock
/// (microseconds).
#[derive(Clone, Copy)]
struct Arrival {
    sent: Instant,
    at: i64,
    bytes: u32,
    probe: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Queue {
    Steady,
    Filling,
    Draining,
}

/// Packets sent within `GROUP`.
#[derive(Clone, Copy)]
struct Group {
    first_sent: Instant,
    last_sent: Instant,
    first_arrival: i64,
    last_arrival: i64,
}

/// WebRTC's trendline estimator: a line through the delay of the last groups of packets,
/// compared with a threshold that adapts to how much the delay varies anyway.
struct Delay {
    previous: Option<Group>,
    current: Option<Group>,
    /// Arrival (ms) and smoothed delay (ms) of the last groups.
    line: VecDeque<(f64, f64)>,
    first_arrival: i64,
    accumulated: f64,
    smoothed: f64,
    groups: u32,
    trend: f64,
    threshold: f64,
    adapted: Option<i64>,
    filling_ms: Option<f64>,
    filling_count: u32,
    queue: Queue,
}
impl Delay {
    fn new() -> Self {
        Self {
            previous: None,
            current: None,
            line: VecDeque::with_capacity(TREND),
            first_arrival: 0,
            accumulated: 0.0,
            smoothed: 0.0,
            groups: 0,
            trend: 0.0,
            threshold: 12.5,
            adapted: None,
            filling_ms: None,
            filling_count: 0,
            queue: Queue::Steady,
        }
    }
    /// In order of arrival.
    fn arrived(&mut self, packet: Arrival) {
        let Some(group) = &mut self.current else {
            self.first_arrival = packet.at;
            self.current = Some(Group::new(packet));
            return;
        };
        if packet.at - group.last_arrival > 3_000_000 {
            *self = Self::new();
            return self.arrived(packet);
        }
        // An older packet that came late says nothing about the queue.
        let Some(since_first) = packet.sent.checked_duration_since(group.first_sent) else {
            return;
        };
        if since_first <= GROUP || group.bursts(packet) {
            group.last_sent = group.last_sent.max(packet.sent);
            group.last_arrival = group.last_arrival.max(packet.at);
            return;
        }
        let complete = *group;
        self.current = Some(Group::new(packet));
        if let Some(previous) = self.previous.replace(complete) {
            let sent = complete.last_sent.saturating_duration_since(previous.last_sent).as_secs_f64() * 1000.0;
            let received = (complete.last_arrival - previous.last_arrival) as f64 / 1000.0;
            self.update(sent, received, complete.last_arrival);
        }
    }
    fn update(&mut self, sent_ms: f64, received_ms: f64, arrival: i64) {
        self.groups = (self.groups + 1).min(1000);
        self.accumulated += received_ms - sent_ms;
        self.smoothed = 0.9 * self.smoothed + 0.1 * self.accumulated;
        if self.line.len() == TREND {
            self.line.pop_front();
        }
        self.line.push_back(((arrival - self.first_arrival) as f64 / 1000.0, self.smoothed));
        let before = self.trend;
        if self.line.len() == TREND {
            self.trend = slope(&self.line).unwrap_or(before);
        }
        if self.groups < 2 {
            return;
        }
        let trend = f64::from(self.groups.min(60)) * self.trend * 4.0;
        if trend > self.threshold {
            let filling = self.filling_ms.map_or(sent_ms / 2.0, |ms| ms + sent_ms);
            self.filling_ms = Some(filling);
            self.filling_count += 1;
            if filling > 10.0 && self.filling_count > 1 && self.trend >= before {
                self.filling_ms = Some(0.0);
                self.filling_count = 0;
                self.queue = Queue::Filling;
            }
        } else {
            self.filling_ms = None;
            self.filling_count = 0;
            self.queue = if trend < -self.threshold { Queue::Draining } else { Queue::Steady };
        }
        self.adapt(trend.abs(), arrival);
    }
    fn adapt(&mut self, trend: f64, arrival: i64) {
        let elapsed = self.adapted.map_or(0, |at| (arrival - at) / 1000).clamp(0, 100) as f64;
        self.adapted = Some(arrival);
        // A sudden drop in capacity isn't how much the delay usually varies.
        if trend <= self.threshold + 15.0 {
            let speed = if trend < self.threshold { 0.039 } else { 0.0087 };
            self.threshold = (self.threshold + speed * (trend - self.threshold) * elapsed).clamp(6.0, 600.0);
        }
    }
}
impl Group {
    fn new(packet: Arrival) -> Self {
        Self { first_sent: packet.sent, last_sent: packet.sent, first_arrival: packet.at, last_arrival: packet.at }
    }
    /// Packets a queue handed on all at once arrive closer together than they were sent.
    fn bursts(&self, packet: Arrival) -> bool {
        let arrived = packet.at - self.last_arrival;
        let sent = packet.sent.saturating_duration_since(self.last_sent).as_micros() as i64;
        sent == 0 || (arrived < sent && arrived <= 5_000 && packet.at - self.first_arrival < 100_000)
    }
}
fn slope(points: &VecDeque<(f64, f64)>) -> Option<f64> {
    let count = points.len() as f64;
    let (x, y) = points.iter().fold((0.0, 0.0), |(x, y), point| (x + point.0 / count, y + point.1 / count));
    let (over, under) = points.iter().fold((0.0, 0.0), |(over, under), point| {
        (over + (point.0 - x) * (point.1 - y), under + (point.0 - x).powi(2))
    });
    (under > 0.0).then(|| over / under)
}

/// How many packets get lost, and how many of them would whatever the rate.
struct Loss {
    lost: u32,
    total: u32,
    since: Instant,
    weighed: Instant,
    /// Loss that stayed when less was sent: a poor radio link, not a full one.
    usual: f64,
    /// Loss has stopped the growth since then; the average so far.
    held: Option<(Instant, f64)>,
    trial: Option<Trial>,
}
/// The rate was lowered to see whether that is what the loss comes from.
#[derive(Clone, Copy)]
struct Trial {
    /// The rate before that, what was really sent, and how much of it got lost.
    rate: f64,
    sent: f64,
    loss: f64,
    /// When what was sent since then begins to show.
    since: Instant,
}
impl Trial {
    /// As much gets lost whatever is sent, so that is how the connection is. On a full one,
    /// hardly anything gets lost any more, or a greater share gets through.
    fn in_vain(&self, loss: f64, sent: f64) -> bool {
        let less = self.sent / sent.max(1.0);
        let through = (1.0 - loss) / (1.0 - self.loss).max(0.01);
        loss >= self.loss * 0.6 && (self.loss < 0.1 || through < 1.0 + 0.4 * (less - 1.0))
    }
}

/// A burst that tries a rate.
struct Probe {
    id: u16,
    rate: f64,
    packets: u32,
    bytes: f64,
}
/// What became of one.
struct Tried {
    id: u16,
    rate: f64,
    at: Instant,
    packets: u32,
    bytes: u32,
    /// When its first and last packet were sent, and the last one's size.
    sent: Option<(Instant, Instant, u32)>,
    /// When they arrived, and the first one's size.
    arrived: Option<(i64, i64, u32)>,
    bytes_arrived: u32,
    packets_arrived: u32,
}

pub(crate) struct Bandwidth {
    /// What is believed to get through, in bits per second on the wire.
    estimate: f64,
    minimum: f64,
    maximum: f64,
    started: Instant,
    updated: Instant,
    round_trip: Duration,
    /// Packets not reported yet; the front has the number `first`.
    sent: VecDeque<Sent>,
    first: u64,
    /// The last report's time and how it reads without wrapping around.
    clock: Option<(u32, i64)>,
    reported: Option<Instant>,
    /// The last ordinary reception report.
    summed_up: Option<Instant>,
    delay: Delay,
    throughput: VecDeque<Arrival>,
    /// The rate at which the queue filled up last.
    capacity: Option<f64>,
    /// What got through when the rate was too much the last time.
    full: Option<f64>,
    lowered: Instant,
    loss: Loss,
    /// The media server's own limit (REMB).
    limit: Option<(f64, Instant)>,
    probe: Option<Probe>,
    probes: u16,
    tried: Vec<Tried>,
    next_probe: Instant,
    probe_rate: Option<f64>,
    /// The rate before the last big drop.
    dropped_from: Option<(f64, Instant)>,
}

impl Bandwidth {
    pub fn new(minimum: u32, start: u32, maximum: u32, now: Instant) -> Self {
        Self {
            estimate: f64::from(start),
            minimum: f64::from(minimum),
            maximum: f64::from(maximum),
            started: now,
            updated: now,
            round_trip: Duration::from_millis(100),
            sent: VecDeque::new(),
            first: 0,
            clock: None,
            reported: None,
            summed_up: None,
            delay: Delay::new(),
            throughput: VecDeque::new(),
            capacity: None,
            full: None,
            lowered: now,
            loss: Loss { lost: 0, total: 0, since: now, weighed: now, usual: 0.0, held: None, trial: None },
            limit: None,
            probe: None,
            probes: 0,
            tried: Vec::new(),
            next_probe: now,
            probe_rate: Some(f64::from(start) * 2.0),
            dropped_from: None,
        }
    }
    pub fn estimate(&self) -> f64 {
        self.estimate
    }
    /// What the video may use at most changed (another quality, or smaller viewers).
    pub fn set_maximum(&mut self, maximum: u32) {
        self.maximum = f64::from(maximum).max(self.minimum);
        self.estimate = self.estimate.min(self.maximum);
        self.probe_rate = self.probe_rate.or(Some(self.estimate * 2.0));
    }
    pub fn set_round_trip(&mut self, round_trip: Duration) {
        self.round_trip = round_trip.clamp(Duration::from_millis(10), Duration::from_secs(1));
    }
    pub fn round_trip(&self) -> Duration {
        self.round_trip
    }

    /// Numbers a packet about to be sent, for the server's reports.
    pub fn send(&mut self, bytes: usize, media: bool, now: Instant) -> u16 {
        let probe = self.probe.as_mut().map(|probe| {
            probe.packets = probe.packets.saturating_sub(1);
            probe.bytes -= bytes as f64;
            probe.id
        });
        if self.probe.as_ref().is_some_and(|probe| probe.packets == 0 && probe.bytes <= 0.0) {
            self.probe = None;
        }
        if let Some(tried) = probe.and_then(|id| self.tried.iter_mut().find(|tried| tried.id == id)) {
            tried.packets += 1;
            tried.bytes += bytes as u32;
        }
        if self.sent.len() == HISTORY {
            self.sent.pop_front();
            self.first += 1;
        }
        self.sent.push_back(Sent { at: now, bytes: bytes as u32, media, probe, arrived: false, counted_lost: false });
        (self.first + self.sent.len() as u64 - 1) as u16
    }

    /// The rate the packets of a running burst go out at.
    pub fn probing(&self) -> Option<f64> {
        self.probe.as_ref().map(|probe| probe.rate)
    }
    /// Nothing is left to fill the burst with.
    pub fn stop_probe(&mut self) {
        self.probe = None;
    }
    /// A picture is about to go out: a good moment to see whether more would get through.
    pub fn picture(&mut self, now: Instant) {
        // Only the reports tell what became of it.
        let hopeful = self.reported.is_some_and(|at| now - at < FRESH);
        if self.probe.is_some() || !hopeful || self.delay.queue == Queue::Filling {
            return;
        }
        let due = now >= self.next_probe && now.saturating_duration_since(self.lowered) >= PROBE_INTERVAL;
        let Some(rate) = self.probe_rate.take().or_else(|| due.then_some(self.estimate * 2.0)) else {
            return;
        };
        let rate = rate.min(self.ceiling());
        if rate < self.estimate * 1.05 {
            return;
        }
        self.next_probe = now + PROBE_INTERVAL;
        self.probes = self.probes.wrapping_add(1);
        self.probe = Some(Probe {
            id: self.probes,
            rate,
            packets: PROBE_PACKETS,
            bytes: rate / 8.0 * PROBE.as_secs_f64(),
        });
        self.tried.retain(|tried| now - tried.at < Duration::from_secs(1));
        self.tried.push(Tried {
            id: self.probes,
            rate,
            at: now,
            packets: 0,
            bytes: 0,
            sent: None,
            arrived: None,
            bytes_arrived: 0,
            packets_arrived: 0,
        });
    }

    fn ceiling(&self) -> f64 {
        self.limit.map_or(self.maximum, |(limit, _)| limit.clamp(self.minimum, self.maximum))
    }

    /// The media server's own limit. As long as that is all it says, it is all there is to go by.
    pub fn limited(&mut self, limit: u32, now: Instant) {
        self.limit = Some((f64::from(limit), now));
        let silent = |last: Option<Instant>| last.is_none_or(|at| now - at >= FRESH);
        if silent(self.reported) && silent(self.summed_up) {
            self.grow_blindly(now);
        }
    }

    /// The share of packets lost, from an ordinary reception report: only used while the
    /// server doesn't tell about each packet.
    pub fn lost(&mut self, fraction: u8, now: Instant) {
        // It covers the time since the last one.
        let since = self.summed_up.replace(now);
        if self.reported.is_none_or(|at| now - at >= FRESH) {
            self.weigh_loss(f64::from(fraction) / 256.0, since.unwrap_or(self.started), now);
        }
    }

    /// When each packet arrived.
    pub fn report(&mut self, report: &Arrivals, now: Instant) {
        self.reported = Some(now);
        // 24 bits of 64 ms: the clock wraps around every 12 days.
        let reference = match self.clock {
            Some((last, extended)) => {
                let ahead = (report.reference.wrapping_sub(last) << 8) as i32 >> 8;
                extended + i64::from(ahead)
            }
            None => i64::from(report.reference),
        };
        self.clock = Some((report.reference, reference));
        let next = self.first + self.sent.len() as u64;
        let behind = u64::from((next as u16).wrapping_sub(report.base));
        let mut arrivals = Vec::with_capacity(report.arrivals.len());
        for (offset, at) in report.arrivals.iter().enumerate() {
            let index = (next + offset as u64).checked_sub(behind + self.first).map(|index| index as usize);
            let Some(sent) = index.and_then(|index| self.sent.get_mut(index)) else { continue };
            match at {
                Some(at) if !sent.arrived => {
                    sent.arrived = true;
                    if sent.counted_lost {
                        self.loss.lost = self.loss.lost.saturating_sub(1);
                    } else if sent.media {
                        self.loss.total += 1;
                    }
                    arrivals.push(Arrival {
                        sent: sent.at,
                        at: reference * 64_000 + i64::from(*at) * 250,
                        bytes: sent.bytes,
                        probe: sent.probe,
                    });
                }
                None if sent.media && !sent.arrived && !sent.counted_lost => {
                    sent.counted_lost = true;
                    self.loss.total += 1;
                    self.loss.lost += 1;
                }
                _ => {}
            }
        }
        while self.sent.front().is_some_and(|sent| now - sent.at > Duration::from_secs(5)) {
            self.sent.pop_front();
            self.first += 1;
        }
        arrivals.sort_by_key(|arrival| arrival.at);
        for arrival in &arrivals {
            self.throughput.push_back(*arrival);
            self.delay.arrived(*arrival);
            if let Some(id) = arrival.probe
                && let Some(tried) = self.tried.iter_mut().find(|tried| tried.id == id)
            {
                tried.arrived(*arrival);
            }
        }
        if let Some(newest) = self.throughput.back().map(|arrival| arrival.at) {
            while self.throughput.front().is_some_and(|arrival| !(0..=THROUGHPUT).contains(&(newest - arrival.at))) {
                self.throughput.pop_front();
            }
        }
        let received = self.received();
        self.weigh_probes(now);
        match self.delay.queue {
            Queue::Filling => self.relieve(received, now),
            // Wait until it is empty again.
            Queue::Draining => {}
            Queue::Steady => self.grow(received, now),
        }
        self.updated = now;
        let elapsed = now - self.loss.since;
        // (Fewer packets than this tell little: of thirty, four get lost now and then where it is
        // one in twenty on average.)
        if (self.loss.total >= 100 && elapsed >= Duration::from_millis(500))
            || (self.loss.total >= 10 && elapsed >= Duration::from_secs(3))
        {
            let loss = f64::from(self.loss.lost) / f64::from(self.loss.total);
            let since = std::mem::replace(&mut self.loss.since, now);
            (self.loss.lost, self.loss.total) = (0, 0);
            self.weigh_loss(loss, since, now);
        }
    }

    /// The rate the server received at lately; none while too little was sent to tell.
    fn received(&self) -> Option<f64> {
        let (first, last) = (self.throughput.front()?, self.throughput.back()?);
        let span = last.at - first.at;
        if self.throughput.len() < 10 || span < THROUGHPUT / 5 {
            return None;
        }
        let bytes: u32 = self.throughput.iter().skip(1).map(|arrival| arrival.bytes).sum();
        Some(f64::from(bytes) * 8.0 * 1e6 / span as f64)
    }
    /// The rate sent at lately.
    fn sending(&self, now: Instant) -> f64 {
        let window = Duration::from_micros(THROUGHPUT as u64);
        let bytes: u64 = self.sent.iter().rev().take_while(|sent| now - sent.at <= window).map(|sent| u64::from(sent.bytes)).sum();
        bytes as f64 * 8.0 / window.as_secs_f64()
    }

    fn lower(&mut self, rate: f64, now: Instant) {
        let rate = rate.max(self.minimum);
        if rate >= self.estimate {
            return;
        }
        if rate < self.estimate * 0.66 {
            self.dropped_from = Some((self.estimate, now));
        }
        self.estimate = rate;
        self.lowered = now;
        self.probe = None;
        self.probe_rate = None;
    }

    /// A queue is filling up: send less than gets through until it is empty.
    fn relieve(&mut self, received: Option<f64>, now: Instant) {
        self.loss.trial = None;
        let patience = self.round_trip.min(Duration::from_millis(200));
        let far_off = received.is_some_and(|received| received < self.estimate / 2.0);
        if now.saturating_duration_since(self.lowered) < patience && !far_off {
            return;
        }
        let rate = match received {
            // Little was sent, so something else filled the queue: what got through says
            // nothing about what could.
            Some(_) if self.sending(now) < self.estimate * 0.5 => self.estimate * BACK_OFF,
            Some(received) => {
                let known = self.capacity.filter(|known| (received / known - 1.0).abs() < 0.3);
                self.capacity = Some(known.map_or(received, |known| known * 0.95 + received * 0.05));
                received * BACK_OFF
            }
            None => self.estimate / 2.0,
        };
        self.lower(rate, now);
    }

    fn grow(&mut self, received: Option<f64>, now: Instant) {
        // After a big drop that is over already, go back at once.
        if let Some((rate, at)) = self.dropped_from
            && now - at >= self.round_trip + Duration::from_millis(200)
        {
            self.dropped_from = None;
            if now - at < PROBE_INTERVAL {
                self.probe_rate = Some(rate * BACK_OFF);
            }
        }
        if self.loss.held.is_some() || self.loss.trial.is_some() {
            return;
        }
        let elapsed = now.saturating_duration_since(self.updated).min(Duration::from_secs(1)).as_secs_f64();
        // What wasn't sent can't show that it would get through.
        let shown = received.map_or(self.estimate, |received| received * 1.5 + 10_000.0);
        if self.estimate >= shown {
            return;
        }
        let near = self.capacity.filter(|capacity| (0.7 * capacity..1.2 * capacity).contains(&received.unwrap_or(0.0)));
        if near.is_none() && received.zip(self.capacity).is_some_and(|(received, capacity)| received > 1.2 * capacity) {
            self.capacity = None;
        }
        // Close to where the queue filled up last, carefully.
        let growth = if near.is_some() { GROWTH / 4.0 } else { GROWTH };
        self.estimate = (self.estimate * (1.0 + growth * elapsed) + 1000.0 * elapsed).min(shown).min(self.ceiling());
    }

    /// `since`: when the packets this loss was counted among began to arrive.
    fn weigh_loss(&mut self, loss: f64, since: Instant, now: Instant) {
        // What is usual is forgotten within a minute, so that it is tried again now and then.
        let elapsed = now.saturating_duration_since(self.loss.weighed).as_secs_f64();
        self.loss.weighed = now;
        self.loss.usual *= 1.0 - (0.02 * elapsed).min(1.0);
        self.loss.usual += (loss - self.loss.usual).min(0.0) * 0.1;
        if let Some(trial) = self.loss.trial {
            // What was sent before the rate was lowered doesn't count.
            if since < trial.since {
                return;
            }
            self.loss.trial = None;
            self.loss.held = None;
            if trial.in_vain(loss, self.sending(now)) {
                self.loss.usual = loss.min(trial.loss).min(MAX_USUAL_LOSS);
                self.estimate = self.estimate.max(trial.rate).min(self.ceiling());
                return;
            }
            self.full = Some(trial.sent * (1.0 - trial.loss));
        }
        let excess = loss - self.loss.usual;
        if excess <= LOW_LOSS {
            self.loss.held = None;
            if self.reported.is_none_or(|at| now - at >= FRESH) {
                self.grow_blindly(now);
            }
            return;
        }
        let (held, average) = self.loss.held.map_or((now, loss), |(held, average)| (held, average * 0.7 + loss * 0.3));
        self.loss.held = Some((held, average));
        if excess > HIGH_LOSS || now - held >= PATIENCE {
            // (A single report about few packets says little, unless it is a disaster.)
            let loss = if excess > HIGH_LOSS { average.max(loss) } else { average };
            let trial = Trial {
                rate: self.estimate,
                sent: self.sending(now),
                loss,
                since: now + self.round_trip + Duration::from_millis(200),
            };
            self.lower(self.estimate * TRIAL.min(1.0 - loss), now);
            self.loss.trial = Some(trial);
        }
    }
    /// Without reports about each packet, all there is to go by is that nothing gets lost.
    fn grow_blindly(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.updated).min(Duration::from_secs(2)).as_secs_f64();
        self.updated = now;
        // What wasn't sent can't show that it would get through.
        if self.sending(now) * 1.5 + 10_000.0 < self.estimate {
            return;
        }
        let growth = match self.full.map(|full| self.estimate / full) {
            Some(share) if share > 1.2 => GROWTH,
            // Close to what was too much the last time, carefully.
            Some(share) if share > 0.7 => GROWTH / 4.0,
            _ => FAST_GROWTH,
        };
        self.estimate = (self.estimate * (1.0 + growth * elapsed)).min(self.ceiling());
    }

    fn weigh_probes(&mut self, now: Instant) {
        let mut result = None;
        self.tried.retain(|tried| {
            let running = self.probe.as_ref().is_some_and(|probe| probe.id == tried.id);
            if running || now - tried.at > Duration::from_secs(1) {
                return running;
            }
            match tried.rate_received() {
                Some(rate) => {
                    result = Some((tried.rate, rate));
                    false
                }
                None => true,
            }
        });
        let Some((rate, received)) = result else { return };
        if self.delay.queue == Queue::Filling || received <= self.estimate {
            return;
        }
        self.estimate = received.min(self.ceiling());
        self.capacity = None;
        if received > rate * 0.7 && rate * 2.0 > self.estimate {
            // It got through: try twice as much.
            self.probe_rate = Some(rate * 2.0);
        }
    }

    /// Follows the server's limit; call it regularly.
    pub fn tick(&mut self, now: Instant) {
        if self.limit.is_some_and(|(_, at)| now - at >= FRESH) {
            self.limit = None;
        }
        self.estimate = self.estimate.min(self.ceiling());
    }
}

impl Tried {
    fn arrived(&mut self, arrival: Arrival) {
        self.packets_arrived += 1;
        self.bytes_arrived += arrival.bytes;
        self.sent = Some(match self.sent {
            Some((first, last, _)) if arrival.sent >= last => (first, arrival.sent, arrival.bytes),
            Some((first, last, bytes)) => (first.min(arrival.sent), last, bytes),
            None => (arrival.sent, arrival.sent, arrival.bytes),
        });
        self.arrived = Some(match self.arrived {
            Some((first, last, _)) if arrival.at < first => (arrival.at, last, arrival.bytes),
            Some((first, last, bytes)) => (first, last.max(arrival.at), bytes),
            None => (arrival.at, arrival.at, arrival.bytes),
        });
    }
    /// The rate the burst got through at, once enough of it did.
    fn rate_received(&self) -> Option<f64> {
        let ((first_sent, last_sent, last_bytes), (first, last, first_bytes)) = (self.sent?, self.arrived?);
        if self.packets_arrived * 5 < self.packets * 4 || self.bytes_arrived * 5 < self.bytes * 4 || self.packets_arrived < 4 {
            return None;
        }
        let rate = |bytes: u32, micros: f64| (micros > 0.0).then(|| f64::from(bytes) * 8.0 * 1e6 / micros);
        let sent = rate(self.bytes_arrived - last_bytes, (last_sent - first_sent).as_micros() as f64).unwrap_or(f64::INFINITY);
        // (All at the same moment, as far as the server's clock tells: as fast as sent.)
        let received = rate(self.bytes_arrived - first_bytes, (last - first) as f64).unwrap_or(sent);
        let slowest = sent.min(received).min(self.rate);
        // Slower than sent: that is all there is, so stay a little below.
        Some(if received < 0.9 * sent.min(self.rate) { slowest * 0.95 } else { slowest })
    }
}
