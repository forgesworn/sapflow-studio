//! Enhanced RTMP (`hvc1` HEVC) publisher with deterministic handshake,
//! bounded chunk I/O, and clean H.264 fallback signaling without ever
//! downgrading transport encryption.
use super::*;
use sapflow_rtmp::{
    amf0::{self, Value},
    chunk::{ChunkReader, ChunkWriter, Read},
    handshake::PACKET,
};
use std::time::SystemTime;

const CONNECT_APP: &str = "app";
const MAX_INPUT: usize = 1 << 20;

pub(super) enum ErtmpOpen {
    Ready(Box<ErtmpWire>),
    FallbackH264,
}

pub(super) struct ErtmpWire {
    start: Instant,
    socket: Transport,
    progress: Progress,
    reader: ChunkReader,
    writer: ChunkWriter,
    in_buf: Vec<u8>,
    stream_id: u32,
    hevc_configured: bool,
    aac_configured: bool,
    finishing: bool,
    out_queue: VecDeque<Vec<u8>>,
    out_bytes: usize,
    opening: Option<receipt::Opening>,
    pub(super) tail: Tail,
}

fn handshake_seed() -> u64 {
    let ns = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0x517c_c1b7_2722_0a95, |d| d.as_nanos() as u64);
    ns ^ 0x9e37_79b9_7f4a_7c15
}

fn build_c0_c1() -> Vec<u8> {
    let mut out = vec![0u8; 1 + PACKET];
    out[0] = 3;
    let mut state = handshake_seed();
    for chunk in out[9..].chunks_mut(8) {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        let bytes = z.to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
    out
}

fn has_hvc1_fourcc(value: &Value) -> bool {
    let Some(list) = value.get("fourCcList") else {
        return false;
    };
    match list {
        Value::StrictArray(items) => items.iter().any(|v| v.as_str() == Some("hvc1")),
        Value::Object(props) | Value::EcmaArray(props) => {
            props.iter().any(|(_, v)| v.as_str() == Some("hvc1"))
        }
        _ => false,
    }
}

fn write_all_nonblocking(
    socket: &mut Transport,
    progress: &Progress,
    bytes: &[u8],
    deadline: Instant,
) -> Result<()> {
    let mut offset = 0;
    while offset < bytes.len() || !socket.flushed() {
        if Instant::now() >= deadline {
            return Err(SLOW);
        }
        progress.check()?;
        socket.service()?;
        if socket.failed_write() {
            return Err(CONNECTION);
        }
        if offset < bytes.len() {
            match socket.write(&bytes[offset..]) {
                Ok(0) => return Err(CONNECTION),
                Ok(n) => {
                    offset += n;
                    continue;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => return Err(CONNECTION),
            }
        }
        thread::sleep(Duration::from_millis(2));
    }
    Ok(())
}

fn encode_command(writer: &ChunkWriter, csid: u8, stream_id: u32, values: &[Value]) -> Vec<u8> {
    let mut payload = Vec::new();
    for v in values {
        amf0::encode(v, &mut payload);
    }
    let mut out = Vec::new();
    writer.write(&mut out, csid, 20, stream_id, 0, &payload);
    out
}

pub(super) fn open(
    mut socket: Transport,
    app: String,
    key: String,
    tc_url: String,
    audio: Option<AacRate>,
    progress: Progress,
    closing: Option<Instant>,
) -> Result<ErtmpOpen> {
    let deadline = Instant::now() + DRAIN_TIMEOUT;
    let deadline = closing.map_or(deadline, |c| c.min(deadline));

    let c0_c1 = build_c0_c1();
    write_all_nonblocking(&mut socket, &progress, &c0_c1, deadline)?;

    let mut rx_buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let mut c2_sent = false;
    while rx_buf.len() < 1 + 2 * PACKET {
        if Instant::now() >= deadline {
            return Err(SLOW);
        }
        progress.check()?;
        socket.service()?;
        if socket.failed_write() {
            return Err(CONNECTION);
        }
        match socket.read(&mut tmp) {
            Ok(0) => return Err(CONNECTION),
            Ok(n) => {
                rx_buf.extend_from_slice(&tmp[..n]);
                if !c2_sent && rx_buf.len() > PACKET {
                    if rx_buf[0] != 3 {
                        return Err(CONNECTION);
                    }
                    let c2 = rx_buf[1..1 + PACKET].to_vec();
                    write_all_nonblocking(&mut socket, &progress, &c2, deadline)?;
                    c2_sent = true;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                thread::sleep(Duration::from_millis(2));
            }
            Err(_) => return Err(CONNECTION),
        }
    }

    let mut opening = audio.map(|_| receipt::Opening::new());
    if let Some(parser) = &mut opening {
        let _ = parser.feed(&rx_buf[..1 + 2 * PACKET]);
    }
    let leftover = rx_buf.split_off(1 + 2 * PACKET);
    rx_buf = leftover;
    if let Some(parser) = &mut opening
        && !rx_buf.is_empty()
        && parser.feed(&rx_buf).is_none()
    {
        opening = None;
    }

    let mut reader = ChunkReader::new(MAX_INPUT);
    let mut writer = ChunkWriter::default();
    let mut open_out = Vec::new();
    writer.write(&mut open_out, 2, 1, 0, 0, &4096u32.to_be_bytes());
    writer.set_chunk_size(4096);
    open_out.extend_from_slice(&encode_command(
        &writer,
        3,
        0,
        &[
            Value::String("connect".into()),
            Value::Number(1.0),
            Value::Object(vec![
                (CONNECT_APP.into(), Value::String(app)),
                ("type".into(), Value::String("nonprivate".into())),
                ("tcUrl".into(), Value::String(tc_url)),
                (
                    "fourCcList".into(),
                    Value::StrictArray(vec![Value::String("hvc1".into())]),
                ),
            ]),
        ],
    ));
    write_all_nonblocking(&mut socket, &progress, &open_out, deadline)?;

    let mut stage = 0u8; // 0 = connect, 1 = createStream, 2 = publish
    let mut stream_id = 0u32;
    let mut tail = Tail::default();

    while stage < 3 {
        let mut parsed_offset = 0;
        while parsed_offset < rx_buf.len() {
            match reader.read(&rx_buf[parsed_offset..]) {
                Ok(Read::NeedMore) => break,
                Ok(Read::Chunk { consumed, message }) => {
                    parsed_offset += consumed;
                    let Some(msg) = message else { continue };
                    match msg.type_id {
                        1 => {
                            let Some(raw) = <[u8; 4]>::try_from(msg.payload.as_slice()).ok() else {
                                return Err(CONNECTION);
                            };
                            reader
                                .set_chunk_size(u32::from_be_bytes(raw))
                                .map_err(|_| CONNECTION)?;
                        }
                        2 => {
                            if let Ok(raw) = <[u8; 4]>::try_from(msg.payload.as_slice()) {
                                reader.abort(u32::from_be_bytes(raw));
                            }
                        }
                        4 if msg.payload.len() >= 6
                            && msg.payload[0] == 0
                            && msg.payload[1] == 6 =>
                        {
                            let mut pong = [0u8; 6];
                            pong[1] = 7;
                            pong[2..6].copy_from_slice(&msg.payload[2..6]);
                            let mut ctrl = Vec::new();
                            writer.write(&mut ctrl, 2, 4, 0, 0, &pong);
                            write_all_nonblocking(&mut socket, &progress, &ctrl, deadline)?;
                        }
                        20 => {
                            let vals = amf0::decode_all(&msg.payload).map_err(|_| CONNECTION)?;
                            let name = vals.first().and_then(Value::as_str).unwrap_or("");
                            let txn = vals.get(1).and_then(Value::as_number).unwrap_or(0.0);
                            if name == "_error" {
                                socket.close();
                                return if stage == 0 {
                                    Ok(ErtmpOpen::FallbackH264)
                                } else {
                                    Err(REFUSED)
                                };
                            }
                            if stage == 0 && name == "_result" && (txn - 1.0).abs() < 0.01 {
                                let supported = vals.get(2).is_some_and(has_hvc1_fourcc)
                                    || vals.get(3).is_some_and(has_hvc1_fourcc);
                                if !supported {
                                    socket.close();
                                    return Ok(ErtmpOpen::FallbackH264);
                                }
                                let create = encode_command(
                                    &writer,
                                    3,
                                    0,
                                    &[
                                        Value::String("createStream".into()),
                                        Value::Number(2.0),
                                        Value::Null,
                                    ],
                                );
                                write_all_nonblocking(&mut socket, &progress, &create, deadline)?;
                                stage = 1;
                            } else if stage == 1 && name == "_result" && (txn - 2.0).abs() < 0.01 {
                                let Some(id) = vals.get(3).and_then(Value::as_number) else {
                                    return Err(CONNECTION);
                                };
                                if !(1.0..=f64::from(u32::MAX)).contains(&id) || id.fract() != 0.0 {
                                    return Err(CONNECTION);
                                }
                                stream_id = id as u32;
                                let pub_cmd = encode_command(
                                    &writer,
                                    8,
                                    stream_id,
                                    &[
                                        Value::String("publish".into()),
                                        Value::Number(3.0),
                                        Value::Null,
                                        Value::String(key.clone()),
                                        Value::String("live".into()),
                                    ],
                                );
                                write_all_nonblocking(&mut socket, &progress, &pub_cmd, deadline)?;
                                stage = 2;
                            } else if stage == 2 && name == "onStatus" {
                                let code = vals
                                    .get(3)
                                    .and_then(|v| v.get("code"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                match code {
                                    "NetStream.Publish.Start" => {
                                        stage = 3;
                                        break;
                                    }
                                    "NetStream.Publish.BadName"
                                    | "NetStream.Publish.Rejected"
                                    | "NetStream.Failed" => {
                                        return Err(REFUSED);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Err(_) => return Err(CONNECTION),
            }
        }
        if parsed_offset > 0 {
            rx_buf.drain(..parsed_offset);
        }
        if stage >= 3 {
            break;
        }
        if Instant::now() >= deadline {
            return Err(SLOW);
        }
        progress.check()?;
        socket.service()?;
        if socket.failed_write() {
            return Err(CONNECTION);
        }
        match socket.read(&mut tmp) {
            Ok(0) => return Err(CONNECTION),
            Ok(n) => {
                if let Some(parser) = &mut opening
                    && parser.feed(&tmp[..n]).is_none()
                {
                    opening = None;
                }
                rx_buf.extend_from_slice(&tmp[..n]);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                thread::sleep(Duration::from_millis(2));
            }
            Err(_) => return Err(CONNECTION),
        }
    }

    if let Some(parser) = &opening {
        tail = parser.finish();
    }
    let mut wire = ErtmpWire {
        start: Instant::now(),
        socket,
        progress,
        reader,
        writer,
        in_buf: rx_buf,
        stream_id,
        hevc_configured: false,
        aac_configured: false,
        finishing: false,
        out_queue: VecDeque::new(),
        out_bytes: 0,
        opening,
        tail,
    };
    if let Some(rate) = audio {
        wire.send_aac_config(&rate.config())?;
    }
    Ok(ErtmpOpen::Ready(Box::new(wire)))
}

impl ErtmpWire {
    fn push_frame(
        &mut self,
        csid: u8,
        type_id: u8,
        ts: u32,
        header: &[u8],
        body: &[u8],
    ) -> Result<()> {
        let mut payload = Vec::with_capacity(header.len() + body.len());
        payload.extend_from_slice(header);
        payload.extend_from_slice(body);
        if self.out_bytes.saturating_add(payload.len()) > (4 << 20) {
            return Err(SLOW);
        }
        let mut chunked = Vec::new();
        self.writer
            .write(&mut chunked, csid, type_id, self.stream_id, ts, &payload);
        self.out_bytes = self.out_bytes.saturating_add(chunked.len());
        self.out_queue.push_back(chunked);
        Ok(())
    }

    pub(super) fn send_hevc_config_at(&mut self, ts: u32, hvcc: &[u8]) -> Result<()> {
        if hvcc.is_empty() {
            return Err(MEDIA);
        }
        self.push_frame(6, 9, ts, &[0x90, b'h', b'v', b'c', b'1'], hvcc)?;
        self.hevc_configured = true;
        Ok(())
    }

    pub(super) fn send_hevc(
        &mut self,
        ts: u32,
        composition_ms: i32,
        keyframe: bool,
        data: &[u8],
    ) -> Result<()> {
        if !self.hevc_configured
            || data.is_empty()
            || !(-8_388_608..=8_388_607).contains(&composition_ms)
        {
            return Err(MEDIA);
        }
        if composition_ms == 0 {
            let tag = [if keyframe { 0x93 } else { 0xA3 }, b'h', b'v', b'c', b'1'];
            self.push_frame(6, 9, ts, &tag, data)
        } else {
            let cts = composition_ms.to_be_bytes();
            let tag = [
                if keyframe { 0x91 } else { 0xA1 },
                b'h',
                b'v',
                b'c',
                b'1',
                cts[1],
                cts[2],
                cts[3],
            ];
            self.push_frame(6, 9, ts, &tag, data)
        }
    }

    pub(super) fn send_aac_config(&mut self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Err(MEDIA);
        }
        self.push_frame(4, 8, 0, &[0xaf, 0], data)?;
        self.aac_configured = true;
        Ok(())
    }

    pub(super) fn send_aac(&mut self, ts: u32, data: &[u8]) -> Result<()> {
        if !self.aac_configured || data.is_empty() {
            return Err(MEDIA);
        }
        self.push_frame(4, 8, ts, &[0xaf, 1], data)
    }

    pub(super) fn finish(&mut self) -> Result<()> {
        self.finishing = true;
        let cmd = encode_command(
            &self.writer,
            8,
            self.stream_id,
            &[
                Value::String("closeStream".into()),
                Value::Number(4.0),
                Value::Null,
            ],
        );
        self.out_bytes = self.out_bytes.saturating_add(cmd.len());
        self.out_queue.push_back(cmd);
        Ok(())
    }

    pub(super) fn socket_writes(&self) -> u64 {
        self.socket.writes
    }

    pub(super) fn socket_close(&mut self) {
        self.socket.close();
    }

    pub(super) fn wait_for_release(&mut self, deadline: Instant) -> Result<()> {
        loop {
            if self.drain_release()? {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(SLOW);
            }
            thread::sleep(remaining.min(Duration::from_millis(2)));
        }
    }

    fn drain_release(&mut self) -> Result<bool> {
        let mut buf = [0u8; 16384];
        let mut remaining = 65536;
        for _ in 0..32 {
            self.progress.check()?;
            self.socket.receive_only()?;
            let limit = buf.len().min(remaining);
            match self.socket.read(&mut buf[..limit]) {
                Ok(0) => return Ok(true),
                Ok(n) => {
                    if let Some(parser) = &mut self.opening {
                        let ok = parser.feed(&buf[..n]).is_some();
                        if parser.closing(&mut self.tail) {
                            return Ok(true);
                        }
                        if !ok {
                            self.opening = None;
                        }
                    }
                    remaining -= n;
                    if remaining == 0 {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if !self.socket.read_pending() {
                        return Ok(false);
                    }
                }
                Err(_) => return Err(CONNECTION),
            }
        }
        Err(SLOW)
    }

    fn drain_reads(&mut self, buf: &mut [u8], deadline: Instant) -> Result<bool> {
        let mut drained = false;
        for _ in 0..16 {
            match self.socket.read(buf) {
                Ok(0) => return Err(CONNECTION),
                Ok(n) => {
                    drained = true;
                    if let Some(parser) = &mut self.opening {
                        let ok = parser.feed(&buf[..n]).is_some();
                        if parser.closing(&mut self.tail) {
                            return Err(CONNECTION);
                        }
                        if !ok {
                            self.opening = None;
                        }
                    }
                    self.in_buf.extend_from_slice(&buf[..n]);
                    let mut parsed = 0;
                    while parsed < self.in_buf.len() {
                        match self.reader.read(&self.in_buf[parsed..]) {
                            Ok(Read::NeedMore) => break,
                            Ok(Read::Chunk { consumed, message }) => {
                                parsed += consumed;
                                if let Some(msg) = message
                                    && msg.type_id == 4
                                    && msg.payload.len() >= 6
                                    && msg.payload[0] == 0
                                    && msg.payload[1] == 6
                                {
                                    let mut pong = [0u8; 6];
                                    pong[1] = 7;
                                    pong[2..6].copy_from_slice(&msg.payload[2..6]);
                                    let mut ctrl = Vec::new();
                                    self.writer.write(&mut ctrl, 2, 4, 0, 0, &pong);
                                    self.out_bytes = self.out_bytes.saturating_add(ctrl.len());
                                    self.out_queue.push_back(ctrl);
                                }
                            }
                            Err(_) => return Err(CONNECTION),
                        }
                    }
                    if parsed > 0 {
                        self.in_buf.drain(..parsed);
                    }
                    if self.in_buf.len() > MAX_INPUT {
                        return Err(CONNECTION);
                    }
                    if Instant::now() >= deadline {
                        return Err(SLOW);
                    }
                    self.progress.check()?;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    break;
                }
                Err(_) => return Err(CONNECTION),
            }
        }
        Ok(drained)
    }

    pub(super) fn pump_until(&mut self, deadline: Instant) -> Result<()> {
        let mut buf = [0u8; 16384];
        loop {
            if Instant::now() >= deadline {
                return Err(SLOW);
            }
            self.progress.check()?;
            let sealing = self.finishing && self.out_queue.is_empty();
            if sealing {
                self.socket.service_close()?;
            } else {
                self.socket.service()?;
            }
            if self.socket.failed_write() {
                return Err(CONNECTION);
            }
            if sealing && self.socket.flushed() {
                return Ok(());
            }
            let drained_read = self.drain_reads(&mut buf, deadline)?;
            let more_read = drained_read || self.socket.read_pending();
            while let Some(front) = self.out_queue.front_mut() {
                if front.is_empty() {
                    self.out_queue.pop_front();
                    continue;
                }
                match self.socket.write(front) {
                    Ok(0) => return Err(CONNECTION),
                    Ok(n) => {
                        self.out_bytes = self.out_bytes.saturating_sub(n);
                        front.drain(..n);
                        if front.is_empty() {
                            self.out_queue.pop_front();
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) =>
                    {
                        break;
                    }
                    Err(_) => return Err(CONNECTION),
                }
            }
            if self.out_queue.is_empty() && !more_read && self.socket.flushed() {
                return Ok(());
            }
            if more_read {
                continue;
            }
            let _ = &self.start;
            thread::sleep(Duration::from_millis(2));
        }
    }

    pub(super) fn verify_close(&mut self, close: Result<()>, deadline: Instant) -> Result<()> {
        if close.is_ok() && self.tail.terminal().is_none() && self.opening.is_some() {
            self.drain_release()?;
        }
        if self.tail.terminal().is_some() {
            if close.is_ok() && self.tail.waiting_for_close() {
                self.wait_for_release(deadline)?;
            }
            if self.tail.terminal() != Some(true) {
                return Err(close.err().unwrap_or(CONNECTION));
            }
            if let Err(error) = close
                && !retryable(error)
            {
                return Err(error);
            }
        } else {
            close?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sapflow_rtmp::{Connection, Event, chunk::Read as ChunkRead};
    use std::{
        io::Read,
        net::{Ipv4Addr, TcpListener},
    };

    #[test]
    fn enhanced_rtmp_negotiates_hvc1_and_frames_hevc_and_aac() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let (mut tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            tcp.set_write_timeout(Some(Duration::from_secs(3))).unwrap();

            let mut c0c1 = [0u8; 1 + PACKET];
            tcp.read_exact(&mut c0c1).unwrap();
            assert_eq!(c0c1[0], 3);
            let mut s0s1s2 = vec![0u8; 1 + 2 * PACKET];
            s0s1s2[0] = 3;
            s0s1s2[1 + PACKET..].copy_from_slice(&c0c1[1..]);
            tcp.write_all(&s0s1s2).unwrap();
            let mut c2 = [0u8; PACKET];
            tcp.read_exact(&mut c2).unwrap();

            let mut reader = ChunkReader::new(MAX_INPUT);
            let writer = ChunkWriter::default();
            let mut buf = Vec::new();
            let mut raw = [0u8; 4096];
            let mut video_tags = Vec::new();
            let mut audio_tags = Vec::new();
            let mut closed = false;

            while !closed {
                let n = tcp.read(&mut raw).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&raw[..n]);
                let mut offset = 0;
                while offset < buf.len() {
                    let ChunkRead::Chunk { consumed, message } =
                        reader.read(&buf[offset..]).unwrap()
                    else {
                        break;
                    };
                    offset += consumed;
                    let Some(msg) = message else { continue };
                    match msg.type_id {
                        1 => {
                            let sz = u32::from_be_bytes(msg.payload[..4].try_into().unwrap());
                            reader.set_chunk_size(sz).unwrap();
                        }
                        20 => {
                            let vals = amf0::decode_all(&msg.payload).unwrap();
                            let cmd = vals[0].as_str().unwrap();
                            let txn = vals[1].as_number().unwrap();
                            if cmd == "connect" {
                                assert_eq!(
                                    vals[2].get("fourCcList"),
                                    Some(&Value::StrictArray(vec![Value::String("hvc1".into())]))
                                );
                                let mut payload = Vec::new();
                                for v in [
                                    Value::String("_result".into()),
                                    Value::Number(txn),
                                    Value::Object(vec![(
                                        "fourCcList".into(),
                                        Value::StrictArray(vec![Value::String("hvc1".into())]),
                                    )]),
                                    Value::Object(vec![(
                                        "code".into(),
                                        Value::String("NetConnection.Connect.Success".into()),
                                    )]),
                                ] {
                                    amf0::encode(&v, &mut payload);
                                }
                                let mut out = Vec::new();
                                writer.write(&mut out, 3, 20, 0, 0, &payload);
                                tcp.write_all(&out).unwrap();
                            } else if cmd == "createStream" {
                                let mut payload = Vec::new();
                                for v in [
                                    Value::String("_result".into()),
                                    Value::Number(txn),
                                    Value::Null,
                                    Value::Number(1.0),
                                ] {
                                    amf0::encode(&v, &mut payload);
                                }
                                let mut out = Vec::new();
                                writer.write(&mut out, 3, 20, 0, 0, &payload);
                                tcp.write_all(&out).unwrap();
                            } else if cmd == "publish" {
                                let mut payload = Vec::new();
                                for v in [
                                    Value::String("onStatus".into()),
                                    Value::Number(0.0),
                                    Value::Null,
                                    Value::Object(vec![(
                                        "code".into(),
                                        Value::String("NetStream.Publish.Start".into()),
                                    )]),
                                ] {
                                    amf0::encode(&v, &mut payload);
                                }
                                let mut out = Vec::new();
                                writer.write(&mut out, 5, 20, 1, 0, &payload);
                                tcp.write_all(&out).unwrap();
                            } else if cmd == "closeStream" {
                                closed = true;
                            }
                        }
                        9 => video_tags.push((msg.timestamp, msg.payload)),
                        8 => audio_tags.push((msg.timestamp, msg.payload)),
                        _ => {}
                    }
                }
                if offset > 0 {
                    buf.drain(..offset);
                }
            }
            (video_tags, audio_tags)
        });

        let mut target = LocalServer::new(addr.port(), "studio-hevc").unwrap();
        target.video_codec = StreamCodec::Hevc;
        let progress = Progress::default();
        let mut broadcast =
            Broadcast::open(Destination::Local(target), Some(AacRate::Hz48000), progress).unwrap();
        assert_eq!(broadcast.negotiated_codec(), StreamCodec::Hevc);

        broadcast
            .push(
                0,
                Packet::HevcPicture {
                    hvcc: Some(vec![1, 2, 3, 4]),
                    data: vec![0, 0, 0, 1, 0x26, 0x01],
                },
            )
            .unwrap();
        broadcast.push(0, Packet::Sound(vec![0xde, 0xad])).unwrap();
        broadcast
            .push(
                33,
                Packet::HevcPicture {
                    hvcc: None,
                    data: vec![0, 0, 0, 1, 0x02, 0x01],
                },
            )
            .unwrap();
        broadcast.finish().unwrap();

        let (video_tags, audio_tags) = server.join().unwrap();
        assert_eq!(video_tags.len(), 3);
        assert_eq!(
            video_tags[0].1,
            vec![0x90, b'h', b'v', b'c', b'1', 1, 2, 3, 4]
        );
        assert_eq!(
            video_tags[1].1,
            vec![0x93, b'h', b'v', b'c', b'1', 0, 0, 0, 1, 0x26, 0x01]
        );
        assert_eq!(
            video_tags[2].1,
            vec![0xA3, b'h', b'v', b'c', b'1', 0, 0, 0, 1, 0x02, 0x01]
        );
        assert_eq!(audio_tags[0].1, vec![0xaf, 0, 0x11, 0x90]);
        assert_eq!(audio_tags[1].1, vec![0xaf, 1, 0xde, 0xad]);
    }

    #[test]
    fn enhanced_rtmp_falls_back_cleanly_to_h264_without_downgrading_tls() {
        // Plain RTMP address must remain strictly refused by Endpoint::parse even with HEVC enabled.
        assert!(Endpoint::parse("rtmp://example.invalid/live").is_err());

        // Sapflow offers hvc1, so take it out of the reply to stand in for a
        // server that does not. Broadcast must fall back to H.264.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let mut saw_fallback_connect = false;
            let mut got_avc = false;
            let mut got_aac = false;
            let mut withheld = 0;
            for attempt in 0..2 {
                let (mut tcp, _) = listener.accept().unwrap();
                tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                tcp.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut conn = Connection::new(attempt + 1);
                let mut buf = [0u8; 4096];
                let mut finished = false;
                while !finished {
                    let n = match tcp.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    conn.feed(&buf[..n]).unwrap();
                    while let Some(ev) = conn.poll().unwrap() {
                        match ev {
                            Event::Publish { app, key } => {
                                saw_fallback_connect = app == "live" && key == "fallback";
                                conn.accept_publish();
                            }
                            Event::Video { .. } => got_avc = true,
                            Event::Audio { .. } => got_aac = true,
                            Event::Finished => {
                                finished = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                    let mut out = conn.take_output();
                    while let Some(at) = out.windows(4).position(|w| w == b"hvc1") {
                        out[at..at + 4].copy_from_slice(b"none");
                        withheld += 1;
                    }
                    if !out.is_empty() {
                        let _ = tcp.write_all(&out);
                    }
                }
            }
            (saw_fallback_connect, got_avc, got_aac, withheld)
        });

        let mut target = LocalServer::new(addr.port(), "fallback").unwrap();
        target.video_codec = StreamCodec::Hevc;
        let progress = Progress::default();
        let mut broadcast =
            Broadcast::open(Destination::Local(target), Some(AacRate::Hz48000), progress).unwrap();
        assert_eq!(broadcast.negotiated_codec(), StreamCodec::H264);

        broadcast
            .push(
                0,
                Packet::Picture {
                    avcc: Some(vec![1, 100, 0, 31]),
                    data: vec![0, 0, 0, 1, 0x65],
                },
            )
            .unwrap();
        broadcast.push(0, Packet::Sound(vec![1, 2])).unwrap();
        broadcast
            .push(
                33,
                Packet::Picture {
                    avcc: None,
                    data: vec![0, 0, 0, 1, 0x41],
                },
            )
            .unwrap();
        broadcast.finish().unwrap();

        let (saw_fallback_connect, got_avc, got_aac, withheld) = server.join().unwrap();
        assert!(saw_fallback_connect && got_avc && got_aac);
        assert_eq!(withheld, 1, "the server's HEVC offer was not withheld");
    }

    #[test]
    fn enhanced_rtmp_sends_hevc_to_sapflow() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            tcp.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut conn = Connection::new(1);
            let mut buf = [0u8; 4096];
            let mut pictures = Vec::new();
            let mut finished = false;
            while !finished {
                let n = match tcp.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                conn.feed(&buf[..n]).unwrap();
                while let Some(ev) = conn.poll().unwrap() {
                    match ev {
                        Event::Publish { .. } => conn.accept_publish(),
                        Event::Video { data, .. } => pictures.push(data),
                        Event::Finished => finished = true,
                        _ => {}
                    }
                }
                let _ = tcp.write_all(&conn.take_output());
            }
            pictures
        });

        let mut target = LocalServer::new(addr.port(), "hevc").unwrap();
        target.video_codec = StreamCodec::Hevc;
        let mut broadcast = Broadcast::open(
            Destination::Local(target),
            Some(AacRate::Hz48000),
            Progress::default(),
        )
        .unwrap();
        assert_eq!(broadcast.negotiated_codec(), StreamCodec::Hevc);
        broadcast
            .push(
                0,
                Packet::HevcPicture {
                    hvcc: Some(vec![1, 2, 3, 4]),
                    data: vec![0, 0, 0, 1, 0x26, 0x01],
                },
            )
            .unwrap();
        broadcast.push(0, Packet::Sound(vec![1, 2])).unwrap();
        broadcast
            .push(
                33,
                Packet::HevcPicture {
                    hvcc: None,
                    data: vec![0, 0, 0, 1, 0x02, 0x01],
                },
            )
            .unwrap();
        broadcast.finish().unwrap();

        let pictures = server.join().unwrap();
        assert!(!pictures.is_empty() && pictures.iter().all(|tag| &tag[1..5] == b"hvc1"));
    }
}
