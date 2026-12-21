use std::time::{Duration, Instant};

/// Deadline belongs to the camera worker, not to an HTTP client or GUI timer.
#[derive(Default)]
pub struct PulseGuard {
    stop_at: Option<Instant>,
    last_pulse: Option<Instant>,
}

impl PulseGuard {
    /// `homing`: pulso de retorno à posição padrão, que precisa da duração
    /// exata do movimento original (inclusive cortes curtos e PTZ manual longo).
    pub fn start(&mut self, now: Instant, millis: u64, automatic: bool, homing: bool) -> bool {
        // A pulse consists of direction + stop. Two pulses/s = four commands/s.
        if automatic
            && (self.stop_at.is_some()
                || self
                    .last_pulse
                    .is_some_and(|last| now.duration_since(last) < Duration::from_millis(550)))
        {
            return false;
        }
        let millis = if homing {
            millis.clamp(20, 10_000)
        } else {
            millis.clamp(80, 200)
        };
        self.stop_at = Some(now + Duration::from_millis(millis));
        if automatic {
            self.last_pulse = Some(now);
        }
        true
    }

    pub fn stop_due(&self, now: Instant) -> bool {
        self.stop_at.is_some_and(|deadline| now >= deadline)
    }

    pub fn stopped(&mut self) {
        self.stop_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stalled_client_cannot_extend_pulse_or_exceed_rate() {
        let t = Instant::now();
        let mut guard = PulseGuard::default();
        assert!(guard.start(t, 5000, true, false));
        assert!(!guard.start(t + Duration::from_millis(50), 150, true, false));
        assert!(guard.stop_due(t + Duration::from_millis(200)));
        guard.stopped();
        assert!(!guard.start(t + Duration::from_millis(300), 150, true, false));
        assert!(guard.start(t + Duration::from_millis(550), 150, true, false));
    }
}
