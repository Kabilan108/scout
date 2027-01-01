//! Which frame of an animation shows.

use scout_preview::Frame;

pub struct Player {
    frames: Vec<Frame>,
    at: usize,
    /// How often it starts over. `None` for ever.
    repeats: Option<u32>,
}

impl Player {
    pub fn new(frames: Vec<Frame>, repeats: Option<u32>) -> Self {
        Self { frames, at: 0, repeats }
    }

    /// The last frame of the last round stays.
    pub fn is_over(&self) -> bool {
        self.at + 1 >= self.frames.len() && self.repeats == Some(0)
    }

    /// How long the frame shows, in seconds.
    pub fn delay(&self) -> f64 {
        f64::from(self.frames[self.at].delay_ms.max(1)) / 1000.0
    }

    pub fn advance(&mut self) -> &Frame {
        if self.at + 1 < self.frames.len() {
            self.at += 1;
        } else if !self.is_over() {
            self.at = 0;
            self.repeats = self.repeats.map(|left| left - 1);
        }
        &self.frames[self.at]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(repeats: Option<u32>, steps: usize) -> Vec<u32> {
        let frame = |delay_ms| Frame { rgba: [0; 4].into(), width: 1, height: 1, delay_ms };
        let mut player = Player::new(vec![frame(10), frame(20), frame(30)], repeats);
        (0..steps).map(|_| player.advance().delay_ms).collect()
    }

    #[test]
    fn plays_as_often_as_the_file_says_and_stays_on_the_last_frame() {
        assert_eq!(order(Some(0), 4), [20, 30, 30, 30]);
        assert_eq!(order(Some(1), 7), [20, 30, 10, 20, 30, 30, 30]);
        assert_eq!(order(None, 7), [20, 30, 10, 20, 30, 10, 20]);
    }
}
