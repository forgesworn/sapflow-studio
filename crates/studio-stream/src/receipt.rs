//! Read Sapflow's optional ingest receipts alongside the pinned RTMP publisher.
//! Only a successfully negotiated publish may use it. Other origins and any
//! invalid or oversized dialogue keep ordinary RTMP behaviour.
use super::Packet;
use sapflow_rtmp::{
    amf0::{self, Value},
    chunk::{ChunkReader, Read},
};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Receipt {
    epoch: u128,
    count: u64,
}

impl Receipt {
    fn parse(description: &str) -> Option<Self> {
        Self::from_fields(description.strip_prefix("Started publishing. SF1:")?)
    }

    fn from_fields(fields: &str) -> Option<Self> {
        let (epoch, count) = fields.split_once(':')?;
        if epoch.len() != 32
            || !epoch
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || count.len() > 20
            || !count.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        Some(Self {
            epoch: u128::from_str_radix(epoch, 16).ok()?,
            count: count.parse().ok()?,
        })
    }
}

const MAX_DIALOGUE: usize = 65536;

pub(super) struct Opening {
    chunks: ChunkReader,
    skipped: usize,
    bytes: Vec<u8>,
    used: usize,
    stream: Option<u32>,
    receipt: Option<Receipt>,
    stopped: Option<Receipt>,
    confirm_close: bool,
}

impl Opening {
    pub(super) fn new() -> Self {
        Self {
            chunks: ChunkReader::new(MAX_DIALOGUE),
            skipped: 0,
            bytes: vec![],
            used: 0,
            stream: None,
            receipt: None,
            confirm_close: false,
            stopped: None,
        }
    }

    pub(super) fn feed(&mut self, data: &[u8]) -> Option<()> {
        self.used = self.used.checked_add(data.len())?;
        if self.used > MAX_DIALOGUE || self.bytes.len().checked_add(data.len())? > MAX_DIALOGUE {
            return None;
        }
        let skip = (3073 - self.skipped).min(data.len()); // S0, S1 and S2.
        self.skipped += skip;
        self.bytes.extend_from_slice(&data[skip..]);
        let mut offset = 0;
        while let Read::Chunk { consumed, message } =
            self.chunks.read(&self.bytes[offset..]).ok()?
        {
            offset += consumed;
            let Some(msg) = message else { continue };
            let value = || Some(u32::from_be_bytes(msg.payload.as_slice().try_into().ok()?));
            match msg.type_id {
                1 => self.chunks.set_chunk_size(value()?).ok()?,
                2 => self.chunks.abort(value()?),
                20 => {
                    let command = amf0::decode_all(&msg.payload).ok()?;
                    if let [name, txn, _, status, ..] = &command[..] {
                        match name.as_str()? {
                            "_result" if msg.stream_id == 0 && txn.as_number() == Some(2.) => {
                                let id = status.as_number()?;
                                if self.stream.is_some()
                                    || !(1.0..=f64::from(u32::MAX)).contains(&id)
                                    || id.fract() != 0.0
                                {
                                    self.stopped = None;
                                    return None;
                                }
                                self.stream = Some(id as u32);
                            }
                            "onStatus"
                                if Some(msg.stream_id) == self.stream
                                    && status.get("code").and_then(Value::as_str)
                                        == Some("NetStream.Publish.Start") =>
                            {
                                if self.receipt.is_some() {
                                    self.stopped = None;
                                    return None;
                                }
                                self.receipt =
                                    Some(Receipt::parse(status.get("description")?.as_str()?)?);
                                // Earlier SF1 releases only acknowledged a server shutdown.
                                self.confirm_close =
                                    matches!(status.get("sf1Close"), Some(Value::Boolean(true)));
                            }
                            "onStatus"
                                if Some(msg.stream_id) == self.stream
                                    && status.get("code").and_then(Value::as_str)
                                        == Some("NetStream.Publish.Notify")
                                    && status.get("level").and_then(Value::as_str)
                                        == Some("status") =>
                            {
                                let Some(fields) = status
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .and_then(|s| s.strip_prefix("Stopped publishing. SF1:"))
                                else {
                                    continue;
                                };
                                let Some(stop) = Receipt::from_fields(fields) else {
                                    self.stopped = None;
                                    return None;
                                };
                                let Some(first) = self.receipt else {
                                    self.stopped = None;
                                    return None;
                                };
                                if stop.epoch != first.epoch
                                    || stop.count < first.count
                                    || self.stopped.is_some()
                                {
                                    self.stopped = None;
                                    return None;
                                }
                                self.stopped = Some(stop);
                            }
                            _ => (),
                        }
                    }
                }
                _ => (),
            }
        }
        self.bytes.drain(..offset);
        // After negotiation a long performance may have many small RTMP
        // acknowledgements. Bound the unparsed bytes and partial messages,
        // not the total acknowledgement traffic for the life of the stream.
        if self.receipt.is_some() {
            self.used = 0;
        }
        Some(())
    }

    pub(super) fn closing(&self, tail: &mut Tail) -> bool {
        if let Some(stop) = self.stopped {
            if tail.receipt.is_none() && !tail.attempted {
                tail.receipt = self.receipt;
                tail.confirm_close = self.confirm_close;
            }
            tail.stopped = Some(stop);
            true
        } else {
            false
        }
    }

    pub(super) fn finish(&self) -> Tail {
        Tail {
            receipt: self.receipt,
            stopped: self.stopped,
            confirm_close: self.confirm_close,
            ..Default::default()
        }
    }
}

// Keep the full 12-second rescue budget even when a resumed connection
// accepts every queued byte locally and immediately breaks. At 48 kHz,
// 563 AAC packets can start in that interval. A receipt still has to
// establish the precise suffix, even for a second cut during recovery.
const MAX_UNITS: usize = 576;
const MAX_BYTES: usize = 1 << 20;

/// At most 576 access units and 1 MiB for uncertain delivery. A server
/// restart, expired grace or impossible count must never cause blind replay.
#[derive(Default)]
pub struct Tail {
    receipt: Option<Receipt>,
    stopped: Option<Receipt>,
    confirm_close: bool,
    bytes: usize,
    units: VecDeque<(u64, Vec<u8>)>,
    pub(super) attempted: bool,
}

impl Tail {
    pub(super) fn remember(&mut self, ms: u64, data: Vec<u8>) {
        self.attempted = true;
        let Some(receipt) = self.receipt.as_mut() else {
            return;
        };
        let Some(count) = receipt.count.checked_add(1) else {
            *self = Self {
                attempted: true,
                ..Default::default()
            };
            return;
        };
        receipt.count = count;
        self.bytes += data.len();
        self.units.push_back((ms, data));
        while self.bytes > MAX_BYTES || self.units.len() > MAX_UNITS {
            if let Some((_, drop)) = self.units.pop_front() {
                self.bytes -= drop.len();
            }
        }
    }

    // After a Sapflow admission only that publication's own matching
    // terminal count can confirm a clean stop without a successor.
    pub(super) fn terminal(&self) -> Option<bool> {
        self.receipt
            // Legacy SF1 only reports shutdown. A received count
            // still overrides an otherwise clean socket release.
            .filter(|_| self.attempted && (self.confirm_close || self.stopped.is_some()))
            .map(|sent| self.stopped == Some(sent))
    }

    // A short received count is already conclusive. No publication
    // may send a second terminal receipt to revise it.
    pub(super) fn waiting_for_close(&self) -> bool {
        self.confirm_close && self.attempted && self.stopped.is_none()
    }

    pub(super) fn stopped(&self) -> bool {
        self.stopped.is_some()
    }

    pub(super) fn missing(&self, next: &Self) -> Option<u64> {
        let (Some(sent), Some(heard)) = (self.receipt, next.receipt) else {
            return None;
        };
        let sealed = if sent.epoch == heard.epoch {
            heard.count
        } else if let Some(stop) = self.stopped
            && stop.epoch == sent.epoch
            && heard.count == 0
        {
            // Only the old socket can confirm its own final drain. An
            // unannounced crash, an occupied successor or a lost notice
            // cannot safely disambiguate packets in the departing socket.
            stop.count
        } else {
            return None;
        };
        sent.count.checked_sub(sealed)
    }

    #[cfg(test)]
    fn recover(self, next: &Self) -> VecDeque<(u64, Packet)> {
        self.reconcile(next, &super::Progress::default())
    }

    pub(super) fn reconcile(
        self,
        next: &Self,
        progress: &super::Progress,
    ) -> VecDeque<(u64, Packet)> {
        let missing = self.missing(next);
        if self.attempted {
            let mut state = progress.activity();
            let report = &mut state.delivery;
            match missing {
                None => report.unverified = report.unverified.saturating_add(1),
                Some(n) => {
                    report.reconciled = report.reconciled.saturating_add(1);
                    if n > self.units.len() as u64 {
                        // Never append just the end of an unrecoverable gap.
                        report.outside_tail = report.outside_tail.saturating_add(n);
                    } else {
                        report.requeued = report.requeued.saturating_add(n);
                    }
                }
            }
        }
        let Some(missing) = missing.filter(|n| *n <= self.units.len() as u64) else {
            return VecDeque::new();
        };
        let confirmed = self.units.len() - missing as usize;
        self.units
            .into_iter()
            .skip(confirmed)
            .map(|(ms, data)| (ms, Packet::Sound(data)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sapflow_rtmp::chunk::ChunkWriter;
    fn at(epoch: u128, count: u64) -> Tail {
        Tail {
            receipt: Some(Receipt { epoch, count }),
            ..Default::default()
        }
    }
    #[test]
    fn the_reconnect_report_distinguishes_expiry_requeue_and_unknown_delivery() {
        let progress = super::super::Progress::default();
        let send = || {
            let mut tail = at(6, 0);
            for i in 0..MAX_UNITS as u64 + 5 {
                tail.remember(i * 21, vec![7]);
            }
            tail
        };
        assert!(send().reconcile(&at(7, 0), &progress).is_empty());
        assert!(send().reconcile(&at(6, 2), &progress).is_empty());
        assert_eq!(
            send()
                .reconcile(&at(6, MAX_UNITS as u64 + 2), &progress)
                .len(),
            3
        );
        let mut plain = Tail::default();
        plain.remember(0, vec![42]);
        assert!(plain.reconcile(&Tail::default(), &progress).is_empty());
        assert!(
            Tail::default()
                .reconcile(&Tail::default(), &progress)
                .is_empty()
        );
        let report = progress.delivery();
        assert_eq!((report.unverified, report.reconciled), (2, 2));
        assert_eq!(
            (report.requeued, report.outside_tail),
            (3, MAX_UNITS as u64 + 3)
        );
    }

    #[test]
    fn strictly_bounded_and_never_guess_which_audio_was_lost() {
        let sender = || {
            let mut t = at(1, 100);
            for i in 0..80 {
                t.remember(i * 21, vec![i as u8; MAX_BYTES / 32]);
            }
            assert_eq!(t.bytes, MAX_BYTES);
            assert_eq!(t.units.len(), 32);
            t
        };
        for next in [
            at(1, 180),
            at(1, 181),
            at(1, 147),
            at(2, 176),
            Tail::default(),
        ] {
            assert!(sender().recover(&next).is_empty());
        }
        let repaired = sender().recover(&at(1, 178));
        assert_eq!(repaired.len(), 2);
        assert_eq!(repaired[0].0, 78 * 21);
        assert!(matches!(&repaired[1].1, Packet::Sound(bytes) if bytes[0]==79));
    }
    #[test]
    fn audio_only_drain_survives_a_full_socket_queue() {
        let mut t = at(7, 0);
        for i in 0..700 {
            t.remember(i * 21, vec![i as u8; 856]);
        }
        assert_eq!(t.units.len(), MAX_UNITS);
        let recovered = t.recover(&at(7, 460));
        assert_eq!(recovered.len(), 240);
        assert_eq!(recovered[0].0, 460 * 21);
    }

    #[test]
    fn a_second_cut_during_the_drain_recovers_every_confirmed_packet() {
        for (sent, heard) in [(396, 74), (563, 0), (576, 0)] {
            let mut t = at(7, 0);
            for i in 0..sent {
                t.remember(i * 1024 / 48, vec![i as u8; 1024]);
            }
            let recovered = t.recover(&at(7, heard));
            assert_eq!(recovered.len() as u64, sent - heard);
            for (i, (ms, unit)) in (heard..sent).zip(recovered) {
                assert_eq!(ms, i * 1024 / 48);
                assert!(matches!(unit, Packet::Sound(data) if data == vec![i as u8; 1024]));
            }
        }
    }

    #[test]
    fn graceful_shutdown_only_replays_a_proven_suffix_into_an_empty_successor() {
        for (epoch, count, successor, recovered) in [
            (42, 1234, 0, 3),
            (42, 1235, 0, 2),
            (42, 1237, 0, 0),
            (42, 1238, 0, 0),
            (42, 1235, 1, 0),
            (43, 1235, 0, 0),
        ] {
            let mut t = at(42, 1234);
            for n in 0..3 {
                t.remember(n, vec![n as u8]);
            }
            t.stopped = Some(Receipt { epoch, count });
            let result = t.recover(&at(44, successor));
            assert_eq!(result.len(), recovered);
            if recovered > 0 {
                assert_eq!(result.front().unwrap().0, count - 1234);
            }
        }
    }

    #[test]
    fn shutdown_requires_a_current_final_count_from_the_admitted_stream() {
        for (id, epoch, count, valid) in [
            (1, 42, 1235, true),
            (1, 41, 1235, false),
            (1, 42, 1233, false),
            (2, 42, 1235, false),
        ] {
            let mut parser = Opening::new();
            parser.feed(&vec![0; 3073]).unwrap();
            parser.stream = Some(1);
            parser.receipt = Some(Receipt {
                epoch: 42,
                count: 1234,
            });
            let mut status = vec![];
            for value in [
                Value::String("onStatus".into()),
                Value::Number(0.),
                Value::Null,
                Value::Object(vec![
                    (
                        "code".into(),
                        Value::String("NetStream.Publish.Notify".into()),
                    ),
                    ("level".into(), Value::String("status".into())),
                    (
                        "description".into(),
                        Value::String(format!("Stopped publishing. SF1:{epoch:032x}:{count}")),
                    ),
                ]),
            ] {
                amf0::encode(&value, &mut status);
            }
            let mut out = vec![];
            let writer = ChunkWriter::default();
            for _ in 0..4500 {
                writer.write(&mut out, 2, 3, 0, 0, &[0; 4]);
            }
            assert!(out.len() > MAX_DIALOGUE);
            writer.write(&mut out, 3, 20, id, 0, &status);
            let mut tail = parser.finish();
            let parsed = out.chunks(13).all(|data| parser.feed(data).is_some());
            assert_eq!(parsed && parser.closing(&mut tail), valid);
            assert_eq!(tail.stopped.is_some(), valid);
        }
    }

    #[test]
    fn a_short_unsolicited_legacy_shutdown_refutes_clean_delivery() {
        let mut sent = Tail {
            receipt: Some(Receipt {
                epoch: 42,
                count: 8,
            }),
            attempted: true,
            ..Default::default()
        };
        assert_eq!(sent.terminal(), None);
        sent.stopped = Some(Receipt {
            epoch: 42,
            count: 7,
        });
        assert_eq!(sent.terminal(), Some(false));
        assert!(!sent.waiting_for_close());
        sent.stopped = sent.receipt;
        assert_eq!(sent.terminal(), Some(true));
        sent.stopped = None;
        sent.confirm_close = true;
        assert_eq!(sent.terminal(), Some(false));
        assert!(sent.waiting_for_close());
        sent.stopped = Some(Receipt {
            epoch: 42,
            count: 7,
        });
        assert!(!sent.waiting_for_close());
    }

    #[test]
    fn fragmented_publish_status_only_on_the_created_stream() {
        for stream in [1, 2] {
            let mut out = vec![0; 3073];
            let writer = ChunkWriter::default();
            for (id, command) in [
                (
                    0,
                    vec![
                        Value::String("_result".into()),
                        Value::Number(2.),
                        Value::Null,
                        Value::Number(1.),
                    ],
                ),
                (
                    stream,
                    vec![
                        Value::String("onStatus".into()),
                        Value::Number(0.),
                        Value::Null,
                        Value::Object(vec![
                            (
                                "code".into(),
                                Value::String("NetStream.Publish.Start".into()),
                            ),
                            (
                                "description".into(),
                                Value::String(format!("Started publishing. SF1:{:032x}:1234", 42)),
                            ),
                        ]),
                    ],
                ),
            ] {
                let mut payload = vec![];
                for value in command {
                    amf0::encode(&value, &mut payload)
                }
                writer.write(&mut out, 3, 20, id, 0, &payload);
            }
            let mut opening = Opening::new();
            for fragment in out.chunks(7) {
                opening.feed(fragment).unwrap();
            }
            assert_eq!(
                opening.finish().receipt,
                (stream == 1).then_some(Receipt {
                    epoch: 42,
                    count: 1234
                })
            );
        }
        assert!(Opening::new().feed(&vec![0; MAX_DIALOGUE + 1]).is_none());
        for bad in [
            "",
            "Started publishing.",
            "Started publishing. SF1:123:4",
            "Started publishing. SF1:00000000000000000000000000000001:+1",
        ] {
            assert_eq!(Receipt::parse(bad), None);
        }
    }

    #[test]
    fn later_feed_none_preserves_valid_stopped_but_rejects_duplicate_stop() {
        let notify = |desc: Option<&str>| {
            let mut fields = vec![
                (
                    "code".into(),
                    Value::String("NetStream.Publish.Notify".into()),
                ),
                ("level".into(), Value::String("status".into())),
            ];
            if let Some(d) = desc {
                fields.push(("description".into(), Value::String(d.into())));
            }
            let mut payload = vec![];
            for value in [
                Value::String("onStatus".into()),
                Value::Number(0.),
                Value::Null,
                Value::Object(fields),
            ] {
                amf0::encode(&value, &mut payload);
            }
            payload
        };
        let setup = || {
            let mut parser = Opening::new();
            parser.feed(&vec![0; 3073]).unwrap();
            parser.stream = Some(1);
            parser.receipt = Some(Receipt {
                epoch: 42,
                count: 10,
            });
            parser
        };
        // Non-SF1 feed None after a valid stopped receipt preserves stopped.
        let mut parser = setup();
        let mut out = vec![];
        let writer = ChunkWriter::default();
        writer.write(
            &mut out,
            3,
            20,
            1,
            0,
            &notify(Some(&format!("Stopped publishing. SF1:{:032x}:12", 42))),
        );
        writer.write(&mut out, 2, 1, 0, 0, &[0; 3]);
        assert!(parser.feed(&out).is_none());
        let mut tail = parser.finish();
        assert!(parser.closing(&mut tail));
        assert_eq!(
            tail.stopped,
            Some(Receipt {
                epoch: 42,
                count: 12
            })
        );
        // A notify without description is ignored instead of disabling the parser.
        let mut parser = setup();
        let mut out = vec![];
        writer.write(&mut out, 3, 20, 1, 0, &notify(None));
        writer.write(
            &mut out,
            3,
            20,
            1,
            0,
            &notify(Some(&format!("Stopped publishing. SF1:{:032x}:13", 42))),
        );
        assert!(parser.feed(&out).is_some());
        let mut tail = Tail::default();
        assert!(parser.closing(&mut tail));
        assert_eq!(
            tail.stopped,
            Some(Receipt {
                epoch: 42,
                count: 13
            })
        );
        // A conflicting duplicate stopped notice clears stopped and is rejected.
        let mut parser = setup();
        let mut out = vec![];
        writer.write(
            &mut out,
            3,
            20,
            1,
            0,
            &notify(Some(&format!("Stopped publishing. SF1:{:032x}:12", 42))),
        );
        writer.write(
            &mut out,
            3,
            20,
            1,
            0,
            &notify(Some(&format!("Stopped publishing. SF1:{:032x}:14", 42))),
        );
        assert!(parser.feed(&out).is_none());
        let mut tail = Tail::default();
        assert!(!parser.closing(&mut tail));
        assert_eq!(tail.stopped, None);
    }
}
