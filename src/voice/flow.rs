//! Credit travels in the opposite direction to the samples it acknowledges.
//! No queue, resampling or replay is allowed in either direction.
use super::{PROTOCOL, Result};
use nuo_protocol::voice::{Event, Format, Request, decode};
use tokio::time::{Duration, Instant};

const ACK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Channel {
    next: u64,
    deadline: Option<Instant>,
}

impl Channel {
    fn send(&mut self, seq: u64, pcm: &str, format: Format) -> Result<()> {
        if self.deadline.is_some() || self.next != seq {
            return Err(PROTOCOL);
        }
        decode(format, pcm).map_err(|_| PROTOCOL)?;
        self.deadline = Some(Instant::now() + ACK_TIMEOUT);
        Ok(())
    }

    fn confirm(&mut self, seq: u64) -> Result<()> {
        if self.next != seq || self.deadline.is_none() {
            return Err(PROTOCOL);
        }
        self.next = seq.checked_add(1).ok_or(PROTOCOL)?;
        self.deadline = None;
        Ok(())
    }
}

pub(super) struct Flow {
    format: Format,
    capture: Channel,
    playback: Channel,
    finished: bool,
}

impl Flow {
    pub fn new(format: Format) -> Self {
        Self {
            format,
            capture: Channel::default(),
            playback: Channel::default(),
            finished: false,
        }
    }

    pub fn deadline(&self, idle: Instant) -> Instant {
        [self.capture.deadline, self.playback.deadline]
            .into_iter()
            .flatten()
            .fold(idle, Instant::min)
    }

    pub fn owner(&mut self, request: &Request) -> Result<()> {
        match request {
            Request::Audio { seq, pcm } if !self.finished => {
                self.capture.send(*seq, pcm, self.format)
            }
            Request::Played { seq } => self.playback.confirm(*seq),
            Request::Finish if !self.finished && self.capture.deadline.is_none() => {
                self.finished = true;
                Ok(())
            }
            _ => Err(PROTOCOL),
        }
    }

    pub fn provider(&mut self, event: &Event) -> Result<()> {
        match event {
            Event::Audio { seq, pcm } => self.playback.send(*seq, pcm, self.format),
            Event::Ack { seq } => self.capture.confirm(*seq),
            Event::Ended if self.finished && self.playback.deadline.is_none() => Ok(()),
            _ => Err(PROTOCOL),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nuo_protocol::voice::encode;
    const PCM: Format = Format::Pcm16Khz;

    #[test]
    fn each_direction_spends_and_returns_exactly_one_credit() {
        let mut flow = Flow::new(PCM);
        let pcm = encode(&vec![17; PCM.frame_bytes()]);
        let input = |seq| Request::Audio {
            seq,
            pcm: pcm.clone(),
        };
        let output = |seq| Event::Audio {
            seq,
            pcm: pcm.clone(),
        };
        assert!(flow.provider(&Event::Ack { seq: 0 }).is_err());
        assert!(flow.owner(&Request::Played { seq: 0 }).is_err());
        assert!(flow.owner(&input(1)).is_err());
        flow.owner(&input(0)).unwrap();
        let idle = Instant::now() + Duration::from_secs(30);
        let deadline = flow.deadline(idle);
        assert!(deadline < idle);
        flow.provider(&output(0)).unwrap();
        assert!(flow.owner(&input(1)).is_err());
        assert!(flow.provider(&output(1)).is_err());
        assert!(flow.provider(&Event::Ack { seq: 1 }).is_err());
        flow.owner(&Request::Played { seq: 0 }).unwrap();
        flow.provider(&output(1)).unwrap();
        assert_eq!(deadline, flow.deadline(idle));
        assert!(flow.owner(&Request::Played { seq: 0 }).is_err());
        flow.provider(&Event::Ack { seq: 0 }).unwrap();
        assert!(flow.owner(&input(0)).is_err());
        flow.owner(&input(1)).unwrap();
        flow.provider(&Event::Ack { seq: 1 }).unwrap();
        flow.owner(&Request::Played { seq: 1 }).unwrap();
        assert_eq!(flow.deadline(idle), idle);
    }

    #[test]
    fn finish_drains_playback_but_never_reopens_capture() {
        let mut flow = Flow::new(PCM);
        let pcm = encode(&vec![0; PCM.frame_bytes()]);
        let input = Request::Audio {
            seq: 0,
            pcm: pcm.clone(),
        };
        assert!(flow.provider(&Event::Ended).is_err());
        flow.owner(&input).unwrap();
        assert!(flow.owner(&Request::Finish).is_err());
        flow.provider(&Event::Ack { seq: 0 }).unwrap();
        flow.owner(&Request::Finish).unwrap();
        assert!(flow.owner(&Request::Finish).is_err());
        assert!(
            flow.owner(&Request::Audio {
                seq: 1,
                pcm: pcm.clone()
            })
            .is_err()
        );
        flow.provider(&Event::Audio { seq: 0, pcm }).unwrap();
        assert!(flow.provider(&Event::Ended).is_err());
        flow.owner(&Request::Played { seq: 0 }).unwrap();
        flow.provider(&Event::Ended).unwrap();
    }

    #[test]
    fn both_streams_enforce_the_negotiated_frame_size() {
        let mut flow = Flow::new(PCM);
        for pcm in [
            encode(&vec![0; Format::Pcm24Khz.frame_bytes()]),
            "!".repeat(856),
        ] {
            assert!(
                flow.owner(&Request::Audio {
                    seq: 0,
                    pcm: pcm.clone()
                })
                .is_err()
            );
            assert!(flow.provider(&Event::Audio { seq: 0, pcm }).is_err());
        }
        assert!(flow.provider(&Event::Ready { format: PCM }).is_err());
    }
}
