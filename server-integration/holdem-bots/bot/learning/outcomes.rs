//! Post-commit field measurement. Each seat-hand has a stable key so offline
//! analysis can discard overlapping log files and repeated notifications.
use super::{BotPersona, CompletedSample, RECIPE_VERSION};
use uuid::Uuid;

impl CompletedSample {
    pub(crate) fn log_shark_results(&self, session: Uuid, humans: usize, beans: bool) {
        if humans == 0 {
            return;
        }
        for seat in &self.seats {
            if seat.assignment.persona != BotPersona::Shark as u8 {
                continue;
            }
            tracing::info!(target: crate::alerting::POKER_HAND_LOG_TARGET,
                hand_id = %self.hand_id, session_id = %session, recipe = RECIPE_VERSION,
                seat = seat.assignment.seat, big_blind = self.bb, beans, humans,
                squid = self.mode == 1, chip_delta = seat.delta, squid_delta = seat.squid_delta,
                "shark_settled_result"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::learning::{HandPolicy, Policy};

    #[test]
    fn field_result_uses_unclipped_settled_chips_for_shark_only() {
        let session = Uuid::from_u128(1);
        let hand = HandPolicy::assigned(
            Uuid::from_u128(2),
            0,
            5,
            [(0, BotPersona::Shark, 1000), (1, BotPersona::Tag, 1000)],
            &Policy::default(),
            true,
        );
        let sample = hand
            .complete(|s| Some(if s == 0 { 1600 } else { 400 }))
            .unwrap();
        let bytes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let output = bytes.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || Capture(output.clone()))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            sample.log_shark_results(session, 0, false);
            sample.log_shark_results(session, 1, true);
        });
        let log = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert_eq!(log.lines().count(), 1);
        assert!(log.contains("shark_settled_result"));
        assert!(log.contains("chip_delta=600"));
        assert!(log.contains("beans=true"));
        assert!(log.contains("seat=0"));
        eprint!("{log}");
    }
}
