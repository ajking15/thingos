//! Hands-free (HF) side of the Bluetooth Hands-Free Profile, just enough to start the phone's
//! voice assistant: the Service Level Connection handshake, then `AT+BVRA` (voice recognition
//! activation). Pure state machine; the RFCOMM socket lives in `voice/linux.rs`.
//!
//! We advertise only "voice recognition activation" (HF feature bit 3): no codec negotiation
//! (so the phone uses narrowband CVSD and we need no SBC encoder), no three-way calling, no
//! call control. Keeping the feature set minimal keeps the handshake short and robust.

/// HF supported features (`AT+BRSF`): bit 3 = voice recognition activation.
pub const HF_FEATURES: u32 = 1 << 3;
/// AG supported features (`+BRSF`): bit 2 = voice recognition function.
pub const AG_VOICE_RECOGNITION: u32 = 1 << 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Brsf,
    CindTest,
    CindRead,
    Cmer,
    Ready,
    BvraOn,
    Active,
    BvraOff,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HfEvent {
    /// Write this AT command (already terminated with `\r`).
    Send(String),
    /// Handshake finished; voice recognition can be requested.
    SlcReady,
    /// The phone's assistant is listening.
    VoiceActive,
    /// The assistant session ended (we stopped it, or the phone did).
    VoiceEnded,
    Failed(String),
}

#[derive(Debug)]
pub struct Hf {
    step: Step,
    ag_features: u32,
}

fn send(cmd: &str) -> HfEvent {
    HfEvent::Send(format!("{cmd}\r"))
}

impl Hf {
    /// Starts the handshake.
    pub fn start() -> (Self, Vec<HfEvent>) {
        (
            Self { step: Step::Brsf, ag_features: 0 },
            vec![send(&format!("AT+BRSF={HF_FEATURES}"))],
        )
    }

    pub fn is_ready(&self) -> bool {
        self.step == Step::Ready
    }

    pub fn is_active(&self) -> bool {
        self.step == Step::Active
    }

    /// Asks the phone to start its assistant (only once the handshake is done).
    pub fn activate_voice(&mut self) -> Vec<HfEvent> {
        if self.step != Step::Ready {
            return vec![];
        }
        self.step = Step::BvraOn;
        vec![send("AT+BVRA=1")]
    }

    /// Asks the phone to stop its assistant.
    pub fn deactivate_voice(&mut self) -> Vec<HfEvent> {
        match self.step {
            Step::Active | Step::BvraOn => {
                self.step = Step::BvraOff;
                vec![send("AT+BVRA=0")]
            }
            _ => vec![],
        }
    }

    /// Handles one line from the phone (audio gateway), without the surrounding `\r\n`.
    pub fn on_line(&mut self, line: &str) -> Vec<HfEvent> {
        let line = line.trim();
        if line.is_empty() {
            return vec![];
        }
        if let Some(rest) = line.strip_prefix("+BRSF:") {
            self.ag_features = rest.trim().parse().unwrap_or(0);
            return vec![];
        }
        if let Some(rest) = line.strip_prefix("+BVRA:") {
            // Unsolicited: the phone ended (0) or started (1) voice recognition itself.
            return match (rest.trim(), self.step) {
                ("0", Step::Active | Step::BvraOn | Step::BvraOff) => {
                    self.step = Step::Done;
                    vec![HfEvent::VoiceEnded]
                }
                ("1", Step::BvraOn) => {
                    self.step = Step::Active;
                    vec![HfEvent::VoiceActive]
                }
                _ => vec![],
            };
        }
        let ok = line == "OK";
        let error = line == "ERROR" || line.starts_with("+CME ERROR");
        if !ok && !error {
            // +CIND, +CIEV, RING, +CLIP, +BCS… are not needed for voice recognition.
            return vec![];
        }
        match (self.step, ok) {
            (Step::Brsf, true) => {
                self.step = Step::CindTest;
                vec![send("AT+CIND=?")]
            }
            (Step::CindTest, true) => {
                self.step = Step::CindRead;
                vec![send("AT+CIND?")]
            }
            (Step::CindRead, true) => {
                self.step = Step::Cmer;
                vec![send("AT+CMER=3,0,0,1")]
            }
            (Step::Cmer, true) => {
                if self.ag_features & AG_VOICE_RECOGNITION == 0 {
                    self.step = Step::Done;
                    return vec![HfEvent::Failed(
                        "This phone doesn't offer voice commands over Bluetooth".into(),
                    )];
                }
                self.step = Step::Ready;
                vec![HfEvent::SlcReady]
            }
            (Step::BvraOn, true) => {
                self.step = Step::Active;
                vec![HfEvent::VoiceActive]
            }
            (Step::BvraOn, false) => {
                self.step = Step::Ready;
                vec![HfEvent::Failed(
                    "The phone didn't start its assistant (is it unlocked and is Siri / Assistant on?)".into(),
                )]
            }
            (Step::BvraOff, _) => {
                self.step = Step::Done;
                vec![HfEvent::VoiceEnded]
            }
            (Step::Brsf | Step::CindTest | Step::CindRead | Step::Cmer, false) => {
                self.step = Step::Done;
                vec![HfEvent::Failed("The phone rejected the hands-free connection".into())]
            }
            _ => vec![],
        }
    }
}

/// Splits complete `\r\n`-terminated lines off the front of `buf`, leaving any partial line.
pub fn take_lines(buf: &mut Vec<u8>) -> Vec<String> {
    let mut lines = Vec::new();
    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buf.drain(..=pos).collect();
        let s = String::from_utf8_lossy(&line).trim().to_string();
        if !s.is_empty() {
            lines.push(s);
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sends(events: &[HfEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                HfEvent::Send(s) => Some(s.trim_end().to_string()),
                _ => None,
            })
            .collect()
    }

    /// Drives the HF through a phone's replies, collecting everything it does.
    fn run(hf: &mut Hf, replies: &[&str]) -> Vec<HfEvent> {
        replies.iter().flat_map(|l| hf.on_line(l)).collect()
    }

    fn connected() -> Hf {
        let (mut hf, first) = Hf::start();
        assert_eq!(sends(&first), ["AT+BRSF=8"]);
        let ev = run(
            &mut hf,
            &[
                "+BRSF: 871", // iPhone-like: includes voice recognition (bit 2)
                "OK",
                "+CIND: (\"service\",(0,1)),(\"call\",(0,1))",
                "OK",
                "+CIND: 1,0",
                "OK",
                "OK",
            ],
        );
        assert_eq!(sends(&ev), ["AT+CIND=?", "AT+CIND?", "AT+CMER=3,0,0,1"]);
        assert!(ev.contains(&HfEvent::SlcReady));
        assert!(hf.is_ready());
        hf
    }

    #[test]
    fn handshake_then_voice_session_we_end() {
        let mut hf = connected();
        assert_eq!(sends(&hf.activate_voice()), ["AT+BVRA=1"]);
        assert_eq!(hf.on_line("OK"), vec![HfEvent::VoiceActive]);
        assert!(hf.is_active());
        assert!(hf.on_line("+CIEV: 2,1").is_empty(), "indicator noise is ignored");
        assert_eq!(sends(&hf.deactivate_voice()), ["AT+BVRA=0"]);
        assert_eq!(hf.on_line("OK"), vec![HfEvent::VoiceEnded]);
    }

    #[test]
    fn phone_ends_the_session_itself() {
        let mut hf = connected();
        hf.activate_voice();
        hf.on_line("OK");
        assert_eq!(hf.on_line("+BVRA: 0"), vec![HfEvent::VoiceEnded]);
    }

    #[test]
    fn phone_without_voice_recognition_is_reported() {
        let (mut hf, _) = Hf::start();
        let ev = run(&mut hf, &["+BRSF: 0", "OK", "OK", "OK", "OK"]);
        assert!(matches!(ev.last(), Some(HfEvent::Failed(m)) if m.contains("voice commands")));
        assert!(hf.activate_voice().is_empty());
    }

    #[test]
    fn refused_activation_and_handshake_errors() {
        let mut hf = connected();
        hf.activate_voice();
        assert!(matches!(hf.on_line("ERROR").as_slice(), [HfEvent::Failed(_)]));
        assert!(hf.is_ready(), "can try again");

        let (mut hf, _) = Hf::start();
        assert!(matches!(hf.on_line("+CME ERROR: 3").as_slice(), [HfEvent::Failed(_)]));
    }

    #[test]
    fn lines_are_split_across_reads() {
        let mut buf = b"\r\n+BRSF: 871\r\n\r\nO".to_vec();
        assert_eq!(take_lines(&mut buf), ["+BRSF: 871"]);
        buf.extend_from_slice(b"K\r\n");
        assert_eq!(take_lines(&mut buf), ["OK"]);
        assert!(buf.is_empty());
    }
}
