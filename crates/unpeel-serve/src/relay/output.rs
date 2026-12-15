//! Link output subscriptions. A bounded reader per visible pane catches up
//! from the journal, then follows the live PTY. Dropping the receiver
//! invalidates queued bytes even if the connection or subscription id is reused.
use super::{
    notify_owner, proto, request_headers, send_plaintext, transport, ActiveSession, DispatchPool,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::json;
use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use unpeel_core::controller_api::ControllerPrincipal;
use unpeel_core::session_host::{self, OutputStreamRead};

const MAX_CREDIT: usize = 512 * 1024;
const PAGE: usize = 64 * 1024;
const MAX_STREAMS: usize = 8;
const MAX_READERS: usize = 32;
static READERS: AtomicUsize = AtomicUsize::new(0);

/// Count actual live readers, including replaced subscriptions still
/// unwinding a snapshot or a socket read. Rapid pane churn stays bounded.
struct ReaderSlot;

impl ReaderSlot {
    fn acquire() -> std::io::Result<Self> {
        READERS
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_READERS).then_some(n + 1)
            })
            .map(|_| Self)
            .map_err(|_| std::io::Error::other("too many Link readers"))
    }
}

impl Drop for ReaderSlot {
    fn drop(&mut self) {
        READERS.fetch_sub(1, Ordering::AcqRel);
    }
}

const IDLE_CHECK: Duration = Duration::from_millis(500);
const LEASE: Duration = Duration::from_secs(30);

pub(super) struct Stream {
    id: String,
    frames: mpsc::Receiver<Vec<u8>>,
    credits: Option<mpsc::SyncSender<usize>>,
}

struct Producer {
    session: String,
    id: String,
    frames: mpsc::SyncSender<Vec<u8>>,
    credits: mpsc::Receiver<usize>,
    credit: usize,
    last_credit: Instant,
    wake: Arc<UnixStream>,
    grid: Option<(u16, u16)>,
}

pub(super) fn control(
    active: &mut ActiveSession,
    request: &proto::TunnelRequest,
    pool: &DispatchPool,
) -> (u16, Vec<u8>) {
    let Some(principal @ ControllerPrincipal::PairedDevice { .. }) =
        crate::mobile::principal_for_bearer(&request_headers(request))
    else {
        return (401, vec![]);
    };
    if !matches!(&principal, ControllerPrincipal::PairedDevice { device_id, .. } if *device_id == active.device_id)
    {
        return (403, vec![]);
    }
    let query = |name: &str| {
        request
            .query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let Some(session) = query("session_id")
        .filter(|s| s.len() <= 128 && *s != "." && crate::mobile::safe_session_id(s))
    else {
        return (400, vec![]);
    };
    let Some(id) = query("subscription_id").filter(|v| uuid::Uuid::parse_str(v).is_ok()) else {
        return (400, vec![]);
    };
    let amount = |key| {
        query(key)?
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=MAX_CREDIT).contains(n))
    };
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/relay/output-stream") => {
            let Some(credit) = amount("credit") else {
                return (400, vec![]);
            };
            let Ok(offset) = query("offset").map(str::parse::<u64>).transpose() else {
                return (400, vec![]);
            };
            if active.streams.len() >= MAX_STREAMS && !active.streams.contains_key(session) {
                return (429, vec![]);
            }
            let Ok(stream) = Stream::start(session, id, offset, credit, pool) else {
                return (503, vec![]);
            };
            active.streams.insert(session.to_owned(), stream);
        }
        ("POST", "/relay/output-credit") => {
            let Some(bytes) = amount("bytes") else {
                return (400, vec![]);
            };
            let Some(stream) = active.streams.get_mut(session).filter(|s| s.id == id) else {
                return (409, vec![]);
            };
            if stream
                .credits
                .as_ref()
                .is_none_or(|sender| sender.try_send(bytes).is_err())
            {
                // Do not silently remove the receiver: a phone can ignore
                // credit acknowledgements. Disconnecting the credit pipe
                // makes the producer finish and drain emits an ended event.
                stream.credits.take();
                return (
                    503,
                    json!({"error":"stream stalled"}).to_string().into_bytes(),
                );
            }
            if let Some(presence) = &pool.presence {
                if presence.touch_output(session, &principal, crate::presence::now_ms()) {
                    let _ = pool.mark_read.send(session.to_owned());
                }
            }
        }
        ("POST", "/relay/output-stream-stop") => {
            if active.streams.get(session).is_some_and(|s| s.id == id) {
                active.streams.remove(session);
            }
        }
        _ => return (404, vec![]),
    }
    (200, json!({"subscription_id": id}).to_string().into_bytes())
}

impl Stream {
    fn start(
        session: &str,
        id: &str,
        offset: Option<u64>,
        credit: usize,
        pool: &DispatchPool,
    ) -> std::io::Result<Self> {
        let slot = ReaderSlot::acquire()?;
        let (send, frames) = mpsc::sync_channel(4);
        let (credits, read) = mpsc::sync_channel(256);
        let mut producer = Producer {
            session: session.to_owned(),
            id: id.to_owned(),
            frames: send,
            credits: read,
            credit,
            last_credit: Instant::now(),
            wake: pool.wake.clone(),
            grid: None,
        };
        std::thread::Builder::new()
            .name("link-output".into())
            .spawn(move || {
                let _slot = slot;
                let _ = producer.run(offset);
                // Receiver disconnect is the terminal event, after queued bytes.
                let wake = producer.wake.clone();
                drop(producer);
                notify_owner(&wake);
            })?;
        Ok(Self {
            id: id.to_owned(),
            frames,
            credits: Some(credits),
        })
    }
}

impl Producer {
    fn grant(&mut self, bytes: usize) {
        self.credit = (self.credit + bytes).min(MAX_CREDIT);
        self.last_credit = Instant::now();
    }

    fn check(&mut self) -> Result<(), String> {
        loop {
            match self.credits.try_recv() {
                Ok(bytes) => self.grant(bytes),
                Err(mpsc::TryRecvError::Disconnected) => return Err("stopped".into()),
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if self.last_credit.elapsed() >= LEASE {
            return Err("expired".into());
        }
        Ok(())
    }

    fn emit(
        &self,
        offset: u64,
        data: &[u8],
        bootstrap: Option<(usize, usize)>,
    ) -> Result<(), String> {
        let mut frame = json!({
            "stream": self.session, "subscriptionID": self.id, "offset": offset,
            "dataB64": STANDARD.encode(data),
            "cols": self.grid.map(|g| g.0), "rows": self.grid.map(|g| g.1),
        });
        if let Some((index, size)) = bootstrap {
            frame["bootstrap"] = json!({"index": index, "final": (index + 1) * PAGE >= size,
                "encoding": "identity", "uncompressedBytes": size, "endOffset": offset});
        }
        self.frames
            .send(frame.to_string().into_bytes())
            .map_err(|_| "stopped")?;
        notify_owner(&self.wake);
        Ok(())
    }

    fn push(&mut self, mut offset: u64, mut data: &[u8]) -> Result<(), String> {
        loop {
            self.check()?;
            if self.credit == 0 {
                let bytes = self.credits.recv_timeout(LEASE).map_err(|_| "no credit")?;
                self.grant(bytes);
            }
            let n = data.len().min(self.credit).min(PAGE);
            self.emit(offset, &data[..n], None)?;
            self.credit -= n.max(1);
            if n == data.len() {
                return Ok(());
            }
            offset += n as u64;
            data = &data[n..];
        }
    }

    fn current_grid(&self) -> Option<(u16, u16)> {
        session_host::request_current_viewport_snapshot_with_timeout(
            &self.session,
            0,
            Some(1),
            Duration::from_millis(100),
        )
        .ok()
        .filter(|s| s.cols > 2 && s.rows > 2)
        .map(|s| (s.cols, s.rows))
    }

    fn run(&mut self, offset: Option<u64>) -> Result<(), String> {
        self.check()?;
        // The initial VT is outside the live byte window. A client grants
        // credit only for incremental bytes. If this Host cannot produce a
        // complete baseline, let the existing paged replay handle it.
        let mut cursor = if let Some(offset) = offset {
            self.grid = self.current_grid();
            offset
        } else {
            let mut baseline = unpeel_core::controller_host::output_snapshot_baseline(
                &self.session,
                2 * 1024 * 1024,
            )
            .ok_or("no snapshot")?;
            let end = baseline.next_offset();
            self.grid = Some((baseline.cols, baseline.rows));
            baseline.vt.append(&mut baseline.data);
            for (index, part) in baseline.vt.chunks(PAGE).enumerate() {
                self.check()?;
                self.emit(end, part, Some((index, baseline.vt.len())))?;
            }
            end
        };
        let mut first = offset.is_some();
        loop {
            self.check()?;
            let chunk =
                session_host::read_output_chunk(&self.session, Some(cursor), Some(PAGE), None)?;
            if !chunk.exists
                || chunk.next_offset.checked_sub(chunk.data.len() as u64) != Some(cursor)
            {
                return Err("journal discontinuity".into());
            }
            if first || !chunk.data.is_empty() {
                self.push(cursor, &chunk.data)?;
                first = false;
            }
            cursor = chunk.next_offset;
            if chunk.data.len() < PAGE {
                break;
            }
        }
        let mut upstream =
            session_host::connect_output_stream(&self.session, cursor, Some(IDLE_CHECK))?;
        let mut grid_checked = Instant::now();
        let mut sent = Instant::now();
        loop {
            self.check()?;
            match session_host::read_output_stream_frame(&mut upstream)? {
                OutputStreamRead::Closed => break,
                OutputStreamRead::Chunk(chunk) => {
                    if chunk.next_offset.checked_sub(chunk.data.len() as u64) != Some(cursor) {
                        return Err("live discontinuity".into());
                    }
                    if !chunk.data.is_empty() {
                        self.push(cursor, &chunk.data)?;
                        cursor = chunk.next_offset;
                        sent = Instant::now();
                    }
                    if chunk.exited {
                        break;
                    }
                }
                OutputStreamRead::TimedOut => {}
            }
            if grid_checked.elapsed() >= IDLE_CHECK {
                grid_checked = Instant::now();
                let grid = self.current_grid().or(self.grid);
                // Empty frames also renew viewer presence via returned credit.
                if grid != self.grid || sent.elapsed() >= Duration::from_secs(5) {
                    self.grid = grid;
                    self.push(cursor, &[])?;
                    sent = Instant::now();
                }
            }
        }
        Ok(())
    }
}

pub(super) fn drain(
    socket: &mut transport::RelaySocket,
    sessions: &mut HashMap<u32, ActiveSession>,
    pool: &DispatchPool,
) -> Result<(), String> {
    // One frame per pane per turn so bulk replay cannot monopolize input.
    let mut ready = vec![];
    for active in sessions.values_mut() {
        active.streams.retain(|session, stream| {
            match stream.frames.try_recv() {
                Ok(frame) => ready.push((active.ticket, frame)),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    let end = json!({"stream": session, "subscriptionID": stream.id,
                        "offset": 0, "event":"ended"});
                    ready.push((active.ticket, end.to_string().into_bytes()));
                    return false;
                }
            }
            true
        });
    }
    if !ready.is_empty() {
        notify_owner(&pool.wake);
    }
    for (ticket, frame) in ready {
        send_plaintext(socket, sessions, ticket, &frame)?;
    }
    Ok(())
}
