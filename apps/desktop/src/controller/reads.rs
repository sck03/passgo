//! Only periodic observations coalesce. Explicit reads keep their original CAS.
use passgo_control::Command;
use std::collections::VecDeque;

const CAPACITY: usize = 8;
#[derive(Default)]
pub(super) struct Reads(VecDeque<Command>);
impl Reads {
    pub fn defer(&mut self, command: Command) -> Result<(), &'static str> {
        if periodic(&command) {
            return Ok(());
        }
        if self.0.len() == CAPACITY {
            return Err("读取队列繁忙，请稍后重试；请求未执行");
        }
        self.0.push_back(command);
        Ok(())
    }
    pub fn next(&mut self) -> Option<Command> {
        self.0.pop_front()
    }
    pub fn pending(&self) -> bool {
        !self.0.is_empty()
    }
}
pub(super) fn periodic(command: &Command) -> bool {
    matches!(
        command,
        Command::Snapshot | Command::Health | Command::Watch { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_reads_are_fifo_and_overflow_is_an_explicit_rejection() {
        let mut reads = Reads::default();
        for after in 0..CAPACITY {
            reads
                .defer(Command::FlowPage {
                    expected_instance: "fixture".into(),
                    expected_generation: 1,
                    after: Some(after as u64),
                })
                .expect("read admitted");
        }
        assert!(reads.defer(Command::VerifySavedConfig).is_err());
        reads
            .defer(Command::Snapshot)
            .expect("periodic observation coalesces");
        for after in 0..CAPACITY {
            assert!(
                matches!(reads.next(), Some(Command::FlowPage { after: Some(n), .. }) if n == after as u64)
            );
        }
        assert!(!reads.pending());
    }
}
