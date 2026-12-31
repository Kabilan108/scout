//! Commands that say when something happened, for `tools/bench`. Times are nanoseconds on the monotonic clock.

use std::collections::VecDeque;
use std::thread::sleep;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};

use crate::frame::{Area, Frame};
use crate::keys::Action;
use crate::screen::{Result, Shot, TAP, now};
use crate::{BEFORE_KEYS, Session};

/// Two colors this close count as the same: the GPU and the CPU shade the edges of letters a little differently.
const SAME: u8 = 12;
/// More pictures than this after one key is an animation, which has no end to time.
const MOST_PICTURES: usize = 60;

/// How a picture has to look before it can be the last one: at least `count` pixels of a color in an area.
pub struct Awaited {
    area: Area,
    color: [u8; 3],
    tolerance: u8,
    count: usize,
}

impl Awaited {
    fn is_met(&self, frame: &Frame) -> bool {
        frame.colored(self.color, self.area, self.tolerance) >= self.count
    }
}

/// What still has to be sent, and when.
type Schedule = VecDeque<(Instant, Action)>;

/// Presses at once and lets go a moment later, so that looking at the screen never waits for a key.
fn schedule(actions: &[Action]) -> Schedule {
    let mut at = Instant::now();
    let mut events = Schedule::new();
    for action in actions {
        match action {
            Action::Sleep(ms) => at += Duration::from_millis(*ms),
            Action::Release(_) => {
                at += TAP;
                events.push_back((at, *action));
            }
            Action::Typed => {}
            _ => events.push_back((at, *action)),
        }
    }
    events
}

/// One key every `interval`, each let go before the next.
fn paced(actions: &[Action], interval: Duration) -> Schedule {
    let start = Instant::now();
    let mut events = Schedule::new();
    for (i, key) in (0_u32..).zip(actions.split_inclusive(|a| *a == Action::Typed)) {
        let mut at = start + interval * i;
        for action in key {
            if matches!(action, Action::Release(_)) {
                at += TAP.min(interval / 3);
            }
            if *action != Action::Typed {
                events.push_back((at, *action));
            }
        }
    }
    events
}

impl Session {
    /// Sends what is due. Returns when a key that isn't a modifier went down.
    fn send_due(&mut self, events: &mut Schedule) -> Result<Option<u64>> {
        let mut pressed = None;
        while let Some((_, action)) = events.pop_front_if(|(at, _)| *at <= Instant::now()) {
            let at = self.screen.send(action)?;
            if let Action::Press(code) = action
                && !matches!(code, 29 | 42 | 56 | 125)
            {
                pressed = Some(at);
            }
        }
        Ok(pressed)
    }

    /// Waits until the screen holds still, and leaves a request for its next change with the compositor.
    fn arm(&mut self, limit: Duration) -> Result<()> {
        let start = Instant::now();
        while let Some(shot) = self.screen.next_change(Instant::now() + BEFORE_KEYS)? {
            self.last = shot.frame;
            if start.elapsed() > limit {
                return Err("the screen never held still".into());
            }
        }
        Ok(())
    }

    /// Follows a band of `color` through a narrow strip of the screen while keys go out at a fixed rate, which the cursor
    /// row is where a list has no text. Answers when each key went down, where the band was before, and when each picture
    /// came that has it elsewhere. The strip is in logical pixels, and so few that reading it back takes no time to speak
    /// of. `held` is as in `time`.
    pub fn rows(
        &mut self,
        strip: &str,
        color: &str,
        interval: Duration,
        [quiet, limit]: [Duration; 2],
        held: Option<(Pid, Duration)>,
        actions: &[Action],
    ) -> Result<String> {
        let color = rgb(color)?;
        self.screen.look_at(Some(self.area(strip)?));
        let outcome = self.follow(color, interval, [quiet, limit], held, actions);
        self.screen.look_at(None);
        outcome
    }

    fn follow(
        &mut self,
        color: [u8; 3],
        interval: Duration,
        [quiet, limit]: [Duration; 2],
        held: Option<(Pid, Duration)>,
        actions: &[Action],
    ) -> Result<String> {
        let mut place = self.screen.glance()?.frame.band(color, SAME);
        let start = Instant::now();
        while let Some(shot) = self.screen.next_change(Instant::now() + BEFORE_KEYS)? {
            place = shot.frame.band(color, SAME);
            if start.elapsed() > limit {
                return Err("the screen never held still".into());
            }
        }
        let first = place.ok_or("no band on the strip before the key")?;
        if let Some((pid, _)) = held {
            kill_process(pid, Signal::STOP)?;
        }
        let mut stopped = held.map(|(pid, pause)| (pid, Instant::now() + pause));
        let outcome = self.follow_keys(color, first, [quiet, limit], &mut stopped, paced(actions, interval));
        if let Some((pid, _)) = stopped {
            kill_process(pid, Signal::CONT)?;
        }
        outcome
    }

    fn follow_keys(
        &mut self,
        color: [u8; 3],
        first: usize,
        [quiet, limit]: [Duration; 2],
        stopped: &mut Option<(Pid, Instant)>,
        mut events: Schedule,
    ) -> Result<String> {
        let (mut pressed, mut frames) = (Vec::new(), Vec::new());
        let (mut place, mut resumed) = (Some(first), 0);
        let mut still = Instant::now();
        let end = still + limit + events.back().map_or(Duration::ZERO, |(at, _)| at.saturating_duration_since(still));
        loop {
            if let Some(at) = self.send_due(&mut events)? {
                pressed.push(at.to_string());
                still = Instant::now();
            }
            if let Some((pid, _)) = stopped.take_if(|(_, until)| *until <= Instant::now()) {
                kill_process(pid, Signal::CONT)?;
                resumed = now();
                still = Instant::now();
            }
            let now = Instant::now();
            if now > end || events.is_empty() && stopped.is_none() && now >= still + quiet && !frames.is_empty() {
                break;
            }
            let next = [events.front().map(|(at, _)| *at), stopped.map(|(_, until)| until)];
            let rest = if frames.is_empty() { end } else { still + quiet };
            let deadline = next.into_iter().flatten().min().unwrap_or(rest);
            let Some(shot) = self.screen.next_change(deadline.max(now))? else { continue };
            let found = shot.frame.band(color, SAME);
            if found != place {
                place = found;
                still = Instant::now();
                frames.push(format!("[{},{},{}]", shot.committed, shot.read, found.map_or("null".to_owned(), |y| y.to_string())));
            }
        }
        let (pressed, frames) = (pressed.join(","), frames.join(","));
        Ok(format!(r#"{{"start":{first},"pressed":[{pressed}],"resumed":{resumed},"frames":[{frames}]}}"#))
    }

    /// Holds a key down for `hold` and lets go: one press, one release. The programs repeat it themselves, as with a real
    /// keyboard. Meanwhile it reads only the barcode of the preview, to know which ones came by. After the release it watches
    /// the list and the barcode until neither has changed for `quiet`. `list` and the two columns of the code are in logical
    /// pixels.
    /// Answers "ok released" when the key goes up, since the caller has things to count from then on.
    pub fn hold(
        &mut self,
        key: Action,
        hold: Duration,
        [quiet, limit]: [Duration; 2],
        list: &str,
        code: [usize; 2],
    ) -> Result<String> {
        let Action::Press(key) = key else { return Err("nothing to hold".into()) };
        let list = self.area(list)?;
        let [clock, data] = code.map(|x| x.saturating_sub(list.x));
        let part = Area { width: data + 4, ..list };
        self.screen.look_at(Some(part));
        let mut last = self.screen.glance()?.frame;
        // The scale of the output: the picture is in pixels.
        let scaled = |x: usize| x * last.width / part.width;
        let (clock, data, names) =
            (scaled(clock), scaled(data), Area { x: 0, y: 0, width: scaled(list.width), height: usize::MAX / 2 });
        let before = last.barcode(clock, data);
        // A strip with both columns and nothing else, which takes hardly any time to read.
        let from = code[0] - 2;
        self.screen.look_at(Some(Area { x: from, width: code[1] - from + 4, ..list }));
        let strip = self.screen.glance()?.frame;
        let [first, second] = code.map(|x| (x - from) * strip.width / (code[1] - from + 4));
        let (mut passing, mut seen) = (Vec::new(), before);
        let pressed = self.screen.send(Action::Press(key))?;
        let up = Instant::now() + hold;
        while let Some(shot) = self.screen.next_change(up)? {
            let code = shot.frame.barcode(first, second);
            if code != seen {
                passing.push(format!("[{},{},{}]", shot.committed, shot.read, code.map_or("null".to_owned(), |c| c.to_string())));
                seen = code;
            }
            if Instant::now() >= up {
                break;
            }
        }
        self.screen.look_at(Some(part));
        sleep(up.saturating_duration_since(Instant::now()));
        let released = self.screen.send(Action::Release(key))?;
        println!("ok\treleased");
        // What is there as the key goes up, which nothing may change afterwards.
        let first = self.screen.glance()?;
        let mut shown = first.frame.barcode(clock, data);
        let line = |shot: &Shot, code: Option<u8>, moved: bool| {
            let number = code.map_or("null".to_owned(), |c| c.to_string());
            format!("[{},{},{number},{moved}]", shot.committed, shot.read)
        };
        let mut frames = vec![line(&first, shown, false)];
        last = first.frame;
        let mut still = Instant::now();
        let end = still + limit;
        loop {
            let now = Instant::now();
            if now >= end || now >= still + quiet {
                break;
            }
            let Some(shot) = self.screen.next_change(end.min(still + quiet))? else { continue };
            let (code, moved) = (shot.frame.barcode(clock, data), shot.frame.differing(&last, names, SAME) > 0);
            if shown != code || moved {
                frames.push(line(&shot, code, moved));
                still = Instant::now();
                shown = code;
            }
            last = shot.frame;
        }
        self.screen.look_at(None);
        let before = before.map_or("null".to_owned(), |c| c.to_string());
        let settled = Instant::now() < end;
        let (frames, passing) = (frames.join(","), passing.join(","));
        Ok(format!(
            r#"{{"pressed":{pressed},"released":{released},"before":{before},"passing":[{passing}],"settled":{settled},"frames":[{frames}]}}"#
        ))
    }

    /// The number of the barcode on screen now, or nothing.
    pub fn code(&mut self, list: &str, code: [usize; 2]) -> Result<String> {
        let list = self.area(list)?;
        let part = Area { width: code[1] - list.x + 4, ..list };
        self.screen.look_at(Some(part));
        let frame = self.screen.glance()?.frame;
        self.screen.look_at(None);
        let [clock, data] = code.map(|x| (x - list.x) * frame.width / part.width);
        Ok(frame.barcode(clock, data).map_or("null".to_owned(), |c| c.to_string()))
    }

    /// How many pictures within `time` changed a part of the screen, which is in logical pixels.
    pub fn changes(&mut self, area: &str, time: Duration) -> Result<String> {
        self.screen.look_at(Some(self.area(area)?));
        let end = Instant::now() + time;
        let (mut last, mut count) = (self.screen.glance()?.frame, 0_u32);
        while let Some(shot) = self.screen.next_change(end)? {
            count += u32::from(last.difference(&shot.frame).is_some());
            last = shot.frame;
            if Instant::now() >= end {
                break;
            }
        }
        self.screen.look_at(None);
        Ok(count.to_string())
    }

    fn area(&self, name: &str) -> Result<Area> {
        self.areas.iter().find(|(n, _)| n == name).map(|(_, a)| *a).ok_or_else(|| format!("no area {name}").into())
    }

    fn kept(&self, name: &str) -> Result<&Frame> {
        self.kept.get(name).ok_or_else(|| format!("no picture {name}").into())
    }

    pub fn set_area(&mut self, name: &str, numbers: &[&str]) -> Result<String> {
        let numbers = numbers.iter().map(|n| n.parse()).collect::<std::result::Result<Vec<usize>, _>>()?;
        let [x, y, width, height] = numbers[..] else { return Err("an area is X Y WIDTH HEIGHT".into()) };
        self.areas.retain(|(n, _)| n != name);
        self.areas.push((name.to_owned(), Area { x, y, width, height }));
        Ok(String::new())
    }

    pub fn keep(&mut self, name: &str) -> Result<String> {
        self.kept.insert(name.to_owned(), self.last.clone());
        Ok(String::new())
    }

    pub fn differing(&mut self, name: &str, area: &str) -> Result<String> {
        self.last = self.screen.capture()?;
        Ok(self.last.differing(self.kept(name)?, self.area(area)?, SAME).to_string())
    }

    pub fn colored(&mut self, area: &str, color: &str, tolerance: &str) -> Result<String> {
        self.last = self.screen.capture()?;
        Ok(self.last.colored(rgb(color)?, self.area(area)?, tolerance.parse()?).to_string())
    }

    /// `AREA:RRGGBB:TOLERANCE:COUNT`, or `-` for nothing.
    pub fn awaited(&self, text: &str) -> Result<Option<Awaited>> {
        if text == "-" {
            return Ok(None);
        }
        let fields: Vec<&str> = text.split(':').collect();
        let [area, color, tolerance, count] = fields[..] else { return Err("await is AREA:RRGGBB:TOLERANCE:COUNT".into()) };
        Ok(Some(Awaited { area: self.area(area)?, color: rgb(color)?, tolerance: tolerance.parse()?, count: count.parse()? }))
    }

    /// Types keys at a fixed rate, whatever the screen does. Every key goes out at its own time from the start, so
    /// one that is late doesn't delay the rest. A pause (`-s`) moves everything after it.
    pub fn pace(&mut self, interval: Duration, actions: &[Action]) -> Result<String> {
        let hold = TAP.min(interval / 2);
        let mut start = Instant::now() + Duration::from_millis(2);
        let (mut sent, mut first, mut last, mut latest) = (0_u32, 0, 0, Duration::ZERO);
        for key in actions.split_inclusive(|a| *a == Action::Typed) {
            start += key
                .iter()
                .map(|a| if let Action::Sleep(ms) = a { Duration::from_millis(*ms) } else { Duration::ZERO })
                .sum::<Duration>();
            let due = start + interval * sent;
            sleep(due.saturating_duration_since(Instant::now()));
            latest = latest.max(due.elapsed());
            for action in key {
                if matches!(action, Action::Release(_)) {
                    sleep(hold);
                }
                last = self.screen.send(*action)?;
                if first == 0 {
                    first = last;
                }
            }
            sent += u32::from(key.last() == Some(&Action::Typed));
        }
        self.screen.delivered()?;
        Ok(format!(r#"{{"sent":{sent},"first":{first},"last":{last},"latest_us":{}}}"#, latest.as_micros()))
    }

    /// Sends one key to a screen that holds still, and says when each new picture came until it held still for
    /// `quiet`. With each comes how many pixels of every area still differ from the last picture. `held` stops a
    /// process just before the key and lets it go on after so many milliseconds: a delay of known length.
    /// Until a picture looks as `awaited`, none counts as the last, so one that takes long isn't missed.
    pub fn time(
        &mut self,
        quiet: Duration,
        limit: Duration,
        held: Option<(Pid, Duration)>,
        awaited: Option<&Awaited>,
        actions: &[Action],
    ) -> Result<String> {
        self.arm(limit)?;
        let mut stopped = None;
        if let Some((pid, pause)) = held {
            kill_process(pid, Signal::STOP)?;
            stopped = Some((pid, Instant::now() + pause));
        }
        let outcome = self.watch(quiet, limit, &mut stopped, awaited, actions);
        if let Some((pid, _)) = stopped {
            kill_process(pid, Signal::CONT)?;
        }
        self.screen.stop_waiting();
        let (pressed, resumed, shots) = outcome?;
        let pictures: Vec<String> = shots.iter().map(|shot| self.picture(shot)).collect();
        Ok(format!(r#"{{"pressed":{pressed},"resumed":{resumed},"pictures":[{}]}}"#, pictures.join(",")))
    }

    fn picture(&self, shot: &Shot) -> String {
        let left: Vec<String> = self
            .areas
            .iter()
            .map(|(name, area)| format!(r#""{name}":{}"#, shot.frame.differing(&self.last, *area, SAME)))
            .collect();
        format!(r#"{{"committed":{},"read":{},"left":{{{}}}}}"#, shot.committed, shot.read, left.join(","))
    }

    fn watch(
        &mut self,
        quiet: Duration,
        limit: Duration,
        stopped: &mut Option<(Pid, Instant)>,
        awaited: Option<&Awaited>,
        actions: &[Action],
    ) -> Result<(u64, u64, Vec<Shot>)> {
        let mut events = schedule(actions);
        let start = Instant::now();
        let (mut pressed, mut resumed, mut shots) = (0, 0, Vec::<Shot>::new());
        let mut still = Instant::now();
        loop {
            if let Some(at) = self.send_due(&mut events)? {
                pressed = at;
            }
            if let Some((pid, _)) = stopped.take_if(|(_, until)| *until <= Instant::now()) {
                kill_process(pid, Signal::CONT)?;
                resumed = now();
            }
            let quiet_ends = still + quiet;
            let done = events.is_empty() && stopped.is_none() && quiet_ends <= Instant::now();
            if done && !shots.is_empty() && awaited.is_none_or(|a| a.is_met(&self.last)) {
                return Ok((pressed, resumed, shots));
            }
            if start.elapsed() > limit {
                let what = if shots.is_empty() { "never changed" } else { "never settled" };
                return Err(format!("the screen {what} within {} ms", limit.as_millis()).into());
            }
            let waits = shots.is_empty() || quiet_ends <= Instant::now();
            let next = [events.front().map(|(at, _)| *at), stopped.map(|(_, until)| until)];
            let deadline = next.into_iter().flatten().min().unwrap_or(if waits { start + limit } else { quiet_ends });
            if let Some(shot) = self.screen.next_change(deadline.max(Instant::now()))?
                && shot.frame.changed_from(&self.last).is_some()
            {
                still = Instant::now();
                self.last = shot.frame.clone();
                shots.push(shot);
                if shots.len() > MOST_PICTURES {
                    return Err(format!("the screen never settled: over {MOST_PICTURES} pictures").into());
                }
            }
        }
    }

    /// Times a window that is about to open. Answers "ok armed" once it watches, for the caller to start the program.
    /// Waits until `area` looks like the picture kept as `ready`, sends the key at once, and waits until it looks like
    /// `acted`. Up to `most` pixels may differ.
    pub fn opening(
        &mut self,
        area: &str,
        most: usize,
        [ready, acted]: [&str; 2],
        limit: Duration,
        actions: &[Action],
    ) -> Result<String> {
        let area = self.area(area)?;
        let (ready, acted) = (self.kept(ready)?.clone(), self.kept(acted)?.clone());
        let apart = ready.differing(&acted, area, SAME);
        if apart <= 3 * most {
            return Err(format!("the key changes only {apart} pixels, too few to tell").into());
        }
        self.arm(limit)?;
        println!("ok\tarmed");
        let start = Instant::now();
        let (mut events, mut pressed) = (Schedule::new(), 0);
        let (mut window, mut listing) = (None, None);
        let end = loop {
            if let Some(at) = self.send_due(&mut events)? {
                pressed = at;
            }
            if start.elapsed() > limit {
                break None;
            }
            let deadline = events.front().map_or(start + limit, |(at, _)| *at);
            let Some(shot) = self.screen.next_change(deadline.max(Instant::now()))? else { continue };
            if window.is_none() && shot.frame.changed_from(&self.last).is_some() {
                window = Some((shot.committed, shot.read));
            }
            if listing.is_none() && shot.frame.differing(&ready, area, SAME) <= most {
                listing = Some((shot.committed, shot.read));
                events = schedule(actions);
            }
            let done = pressed != 0 && shot.frame.differing(&acted, area, SAME) <= most;
            self.last = shot.frame;
            if done {
                break Some((shot.committed, shot.read));
            }
        };
        for (_, action) in events {
            self.screen.send(action)?;
        }
        self.screen.stop_waiting();
        let pair = |times: Option<(u64, u64)>| times.map_or("null".to_owned(), |(c, r)| format!("[{c},{r}]"));
        let (window, listing, end) = (pair(window), pair(listing), pair(end));
        Ok(format!(r#"{{"window":{window},"listing":{listing},"pressed":{pressed},"acted":{end}}}"#))
    }
}

fn rgb(color: &str) -> Result<[u8; 3]> {
    let [_, r, g, b] = u32::from_str_radix(color, 16)?.to_be_bytes();
    Ok([r, g, b])
}

pub fn held(pid: &str, pause: Duration) -> Result<Option<(Pid, Duration)>> {
    // As a number without a sign: a negative one would name a whole group of processes.
    match i32::try_from(pid.parse::<u32>()?)? {
        0 => Ok(None),
        1 => Err("process 1 is not scout".into()),
        pid => Ok(Pid::from_raw(pid).map(|pid| (pid, pause))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_goes_down_at_once_and_up_later() {
        let start = Instant::now();
        let events = schedule(&crate::keys::parse(&["G"]).unwrap());
        let at = |i: usize| events[i].0.duration_since(start);
        assert_eq!(events.len(), 6);
        assert!(at(2) < TAP && events[2].1 == Action::Press(34));
        assert!(at(3) >= TAP && events[3].1 == Action::Release(34));
    }

    #[test]
    fn paced_keys_have_a_fixed_time_each() {
        let interval = Duration::from_millis(30);
        let events = paced(&crate::keys::parse(&["jjj"]).unwrap(), interval);
        let downs: Vec<_> = events.iter().filter(|(_, a)| matches!(a, Action::Press(_))).map(|(at, _)| *at).collect();
        assert_eq!(events.len(), 6);
        assert_eq!([downs[1] - downs[0], downs[2] - downs[1]], [interval; 2]);
        assert!(events.iter().is_sorted_by_key(|(at, _)| *at));
    }

    #[test]
    fn only_a_real_process_is_held() {
        assert!(held("0", TAP).unwrap().is_none());
        assert!(held("1", TAP).is_err() && held("-5", TAP).is_err() && held("x", TAP).is_err());
        assert!(held("77", TAP).unwrap().is_some());
    }
}
