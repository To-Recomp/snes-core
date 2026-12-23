//! Linear stereo resampler, pull based.

pub struct Resampler {
    base: f64,
    step: f64,
    frac: f64,
    cur: [i16; 2],
    next: [i16; 2],
}

impl Resampler {
    /// `step` = source_rate / dest_rate.
    pub fn new(src_rate: u32, dst_rate: u32) -> Self {
        let step = src_rate as f64 / dst_rate as f64;
        Resampler {
            base: step,
            step,
            frac: 0.0,
            cur: [0; 2],
            next: [0; 2],
        }
    }

    /// Multiply the nominal step by `scale` (1.0 = exact ratio); takes effect on the next output frame.
    pub fn set_scale(&mut self, scale: f64) {
        self.step = self.base * scale;
    }

    /// Produce one output frame. `pull` supplies source frames; when it returns None (underrun)
    /// the output holds the last source frame and no source time advances.
    pub fn next_frame(&mut self, mut pull: impl FnMut() -> Option<[i16; 2]>) -> [i16; 2] {
        while self.frac >= 1.0 {
            match pull() {
                Some(s) => {
                    self.cur = self.next;
                    self.next = s;
                    self.frac -= 1.0;
                }
                None => {
                    return self.next;
                }
            }
        }
        let t = self.frac;
        self.frac += self.step;
        let l = self.cur[0] as f64 + (self.next[0] as f64 - self.cur[0] as f64) * t;
        let r = self.cur[1] as f64 + (self.next[1] as f64 - self.cur[1] as f64) * t;
        [l as i16, r as i16]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(src: &[[i16; 2]], sr: u32, dr: u32, n: usize) -> Vec<[i16; 2]> {
        let mut it = src.iter().copied();
        let mut r = Resampler::new(sr, dr);
        (0..n).map(|_| r.next_frame(|| it.next())).collect()
    }

    #[test]
    fn unity_is_delayed_passthrough() {
        let src: Vec<[i16; 2]> = (1..=6).map(|i| [i * 100, -i * 100]).collect();
        let out = run(&src, 100, 100, 5);
        // first frame is the zero initial state; then source follows with a 2 frame delay
        assert_eq!(out[2], [100, -100]);
        assert_eq!(out[3], [200, -200]);
        assert_eq!(out[4], [300, -300]);
    }

    #[test]
    fn upsample_interpolates() {
        let src = [[0, 0], [1000, 2000], [1000, 2000], [1000, 2000]];
        let out = run(&src, 1, 2, 6);
        // mid-points between consecutive source frames appear
        assert!(out.contains(&[500, 1000]));
    }

    #[test]
    fn rate_ratio_consumes_proportionally() {
        let src: Vec<[i16; 2]> = vec![[1, 1]; 40_000];
        let mut it = src.iter().copied();
        let mut consumed = 0;
        let mut r = Resampler::new(32768, 48000);
        for _ in 0..48000 {
            r.next_frame(|| {
                consumed += 1;
                it.next()
            });
        }
        assert!((consumed as i64 - 32768).abs() <= 2, "{consumed}");
    }

    #[test]
    fn underrun_holds_without_advancing() {
        let mut r = Resampler::new(1, 1);
        let a = r.next_frame(|| Some([5, 5]));
        let _ = a;
        let b = r.next_frame(|| None);
        let c = r.next_frame(|| None);
        assert_eq!(b, c);
    }
}
