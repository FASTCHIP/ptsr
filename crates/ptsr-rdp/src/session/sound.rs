//! MS-RDPEA v8 on the static rdpsnd channel. No audio devices or packet queue.
use ironrdp_pdu::gcc::ChannelName;
use ironrdp_svc::{SvcClientProcessor, SvcMessage, SvcProcessor};

const CLOSE: u8 = 1;
const WAVE_CONFIRM: u8 = 5;
const TRAINING: u8 = 6;
const FORMATS: u8 = 7;
const QUALITY: u8 = 12;
const WAVE2: u8 = 13;
const VERSION: u16 = 8;
// WAVEFORMATEX, PCM signed 16-bit LE stereo at 48 kHz, no codec extension.
const PCM: [u8; 18] = [1, 0, 2, 0, 128, 187, 0, 0, 0, 238, 2, 0, 4, 0, 16, 0, 0, 0];

/// One complete, borrowed frame-aligned block. `data` is interleaved S16LE.
pub struct PcmBlock<'a> {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub timestamp: u16,
    pub audio_timestamp: u32,
    pub number: u8,
    pub data: &'a [u8],
}

/// Owned by one login. Consume synchronously without waiting or retaining a queue.
/// Return true only after consuming the entire block. A refusal sends no Wave Confirm.
pub trait PcmSink: Send + Sync {
    /// False once this direction was stopped, failed, refused or finished.
    fn allowed(&self) -> bool {
        true
    }
    /// The login ended normally; release the endpoint without claiming a device error.
    fn finish(&mut self) {}
    /// The server closed the channel or refused negotiation.
    fn server_stopped(&mut self) {}
    /// The latest FORMATS list has no format this client accepts.
    fn unsupported_format(&mut self) {}
    /// A new FORMATS list arrives; a previous stream flag no longer describes it.
    fn renegotiated(&mut self) {}
    fn consume(&mut self, block: PcmBlock<'_>) -> bool;
}

pub(super) struct Sound {
    sink: Box<dyn PcmSink>,
    negotiated: bool,
}
impl std::fmt::Debug for Sound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sound")
            .field("negotiated", &self.negotiated)
            .finish_non_exhaustive()
    }
}
fn word(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

// Validate the full list, including any records after the selected format.
fn offers_pcm(body: &[u8]) -> bool {
    if body.len() < 20 || word(body, 17) < VERSION {
        return false;
    }
    let mut list = &body[20..];
    let mut found = false;
    for _ in 0..word(body, 14) {
        if list.len() < 18 {
            return false;
        }
        found |= list[..18] == PCM;
        let Some(rest) = list.get(18 + usize::from(word(list, 16))..) else {
            return false;
        };
        list = rest;
    }
    found && list.is_empty()
}
impl Sound {
    pub(super) fn new(sink: Box<dyn PcmSink>) -> Self {
        Self {
            sink,
            negotiated: false,
        }
    }
    pub(super) fn finish(&mut self) {
        self.negotiated = false;
        self.sink.finish();
    }
    fn server_stopped(&mut self) {
        self.negotiated = false;
        self.sink.server_stopped();
    }
    fn receive(&mut self, packet: &[u8]) -> Vec<SvcMessage> {
        if !self.sink.allowed() {
            self.finish();
            return vec![];
        }
        match packet.first() {
            Some(&CLOSE) => {
                self.server_stopped();
                return vec![];
            }
            Some(&FORMATS) => {
                self.negotiated = false;
                self.sink.renegotiated();
            }
            _ => {}
        }
        if packet.len() < 4 || usize::from(word(packet, 2)) != packet.len() - 4 {
            if packet.first() == Some(&FORMATS) {
                self.sink.unsupported_format();
            }
            return vec![];
        }
        let b = &packet[4..];
        match packet[0] {
            FORMATS if offers_pcm(b) => {
                // ALIVE only; no volume, pitch or UDP. One entry, so the only
                // legal index in a subsequent Wave2 is zero, not the server index.
                let mut answer = vec![0u8; 24];
                answer[0] = FORMATS;
                answer[2] = 38;
                answer[4] = 1;
                answer[18] = 1;
                answer[21..23].copy_from_slice(&VERSION.to_le_bytes());
                answer.extend_from_slice(&PCM);
                self.negotiated = true;
                vec![answer.into(), vec![QUALITY, 0, 4, 0, 2, 0, 0, 0].into()]
            }
            FORMATS => {
                // The list was well-formed but offered no PCM our endpoint accepts.
                self.sink.unsupported_format();
                vec![]
            }
            TRAINING if self.negotiated && b.len() >= 4 => {
                vec![vec![TRAINING, 0, 4, 0, b[0], b[1], b[2], b[3]].into()]
            }
            WAVE2
                if self.negotiated
                    && b.len() >= 16
                    && b.len().is_multiple_of(4)
                    && word(b, 2) == 0 =>
            {
                let block = PcmBlock {
                    sample_rate: 48000,
                    channels: 2,
                    bits_per_sample: 16,
                    timestamp: word(b, 0),
                    audio_timestamp: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
                    number: b[4],
                    data: &b[12..],
                };
                if self.sink.consume(block) {
                    return vec![vec![WAVE_CONFIRM, 0, 4, 0, b[0], b[1], b[4], 0].into()];
                }
                vec![]
            }
            _ => vec![],
        }
    }
}
impl SvcProcessor for Sound {
    fn channel_name(&self) -> ChannelName {
        ChannelName::new(*b"rdpsnd\0\0")
    }
    fn start(&mut self) -> ironrdp_pdu::PduResult<Vec<SvcMessage>> {
        self.negotiated = false;
        Ok(vec![])
    }
    fn process(&mut self, payload: &[u8]) -> ironrdp_pdu::PduResult<Vec<SvcMessage>> {
        Ok(self.receive(payload))
    }
}
impl SvcClientProcessor for Sound {}
ironrdp_svc::impl_as_any!(Sound);

#[cfg(test)]
mod tests {
    use super::*;
    struct Once(bool);
    impl PcmSink for Once {
        fn consume(&mut self, b: PcmBlock<'_>) -> bool {
            assert_eq!(b.data, [0, 128, 255, 127]);
            std::mem::take(&mut self.0)
        }
    }
    #[test]
    fn pcm_requires_complete_offer_and_consumption_before_confirmation() {
        let mut s = Sound::new(Box::new(Once(true)));
        let wave = [
            13, 0, 16, 0, 1, 2, 0, 0, 255, 0, 0, 0, 7, 0, 0, 0, 0, 128, 255, 127,
        ];
        assert!(s.receive(&wave).is_empty());
        let mut offer = vec![0; 24];
        offer[0] = 7;
        offer[2] = 38;
        offer[18] = 1;
        offer[21] = 8;
        offer.extend_from_slice(&PCM);
        for (i, v) in [(21, 7), (24, 3), (18, 2), (40, 1), (28, 0)] {
            let mut bad = offer.clone();
            bad[i] = v;
            assert!(s.receive(&bad).is_empty() && s.receive(&wave).is_empty());
        }
        assert_eq!(s.receive(&offer).len(), 2);
        for (i, v) in [(2, 15), (6, 1)] {
            let mut bad = wave;
            bad[i] = v;
            assert!(s.receive(&bad).is_empty());
        }
        let mut odd = wave;
        odd[2] = 15;
        assert!(s.receive(&odd[..19]).is_empty());
        assert_eq!(
            s.receive(&wave)[0].encode_unframed_pdu().unwrap(),
            [5, 0, 4, 0, 1, 2, 255, 0]
        );
        assert!(s.receive(&wave).is_empty());
        s.receive(&[CLOSE, 0, 0, 0]);
        assert!(!s.negotiated);
        s.receive(&offer);
        s.receive(&offer[..12]);
        assert!(!s.negotiated);
    }

    #[test]
    fn team11_truncated_reoffer_needs_fresh_formats() {
        let mut offer = vec![0; 24];
        offer[0] = 7;
        offer[2] = 38;
        offer[18] = 1;
        offer[21] = 8;
        offer.extend_from_slice(&PCM);

        let wave = [
            13, 0, 16, 0, 1, 2, 0, 0, 255, 0, 0, 0, 7, 0, 0, 0, 0, 128, 255, 127,
        ];

        for n in 1..offer.len() {
            let mut s = Sound::new(Box::new(Once(true)));
            assert_eq!(s.receive(&offer).len(), 2, "prefix {n}");
            assert!(s.receive(&offer[..n]).is_empty(), "prefix {n}");
            assert!(s.receive(&wave).is_empty(), "prefix {n}");

            assert_eq!(s.receive(&offer).len(), 2, "prefix {n}");
            let ack = s.receive(&wave);
            assert_eq!(ack.len(), 1, "prefix {n}");
            assert_eq!(
                ack[0].encode_unframed_pdu().unwrap(),
                [5, 0, 4, 0, 1, 2, 255, 0],
                "prefix {n}"
            );
            assert!(s.receive(&wave).is_empty(), "prefix {n}");
        }
    }
}
