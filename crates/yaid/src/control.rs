//! Bounded, one-packet control requests. Socket credentials are checked before
//! any mutation. An epoll token is a wake-up hint, never a descriptor index.
use crate::{limits, logging::Logger, service::Manager, shutdown::Request};
use core::{fmt::Write, str};
use yaid_common::{
    abi::*,
    fixed::TextBuffer,
    protocol as p,
    syscall::{self, Errno, Fd, Power, Result},
};

pub const TOKEN: u64 = 4;
struct Client {
    fd: Fd,
    uid: u32,
    deadline: u64,
    response: [u8; p::MAX],
    response_len: usize,
}
pub struct Control {
    listener: Fd,
    clients: [Option<Client>; limits::IPC_CLIENTS],
    retry: Option<u64>,
    cursor: usize,
    ready: bool,
    closing_at: Option<u64>,
}
impl Control {
    pub fn new(epoll: &Fd) -> Result<Self> {
        let run = syscall::open(c"/run", O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)?;
        syscall::trusted_directory(&run)?;
        match syscall::mkdir(c"/run/yaid", 0o755) {
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(e) => return Err(e),
        }
        let dir = syscall::open(
            c"/run/yaid",
            O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC,
        )?;
        syscall::trusted_directory(&dir)?;
        // PID 1 is the only server, and the containing directory is root-owned.
        match syscall::unlink_socket(p::SOCKET) {
            Ok(()) | Err(Errno::ENOENT) => {}
            Err(e) => return Err(e),
        }
        let listener = syscall::control_listener(p::SOCKET)?;
        syscall::chmod(p::SOCKET, 0o666)?;
        syscall::epoll_add(epoll, &listener, TOKEN)?;
        Ok(Self {
            listener,
            clients: [const { None }; limits::IPC_CLIENTS],
            retry: None,
            cursor: 0,
            ready: true,
            closing_at: None,
        })
    }
    pub fn has_pending(&self, now: u64) -> bool {
        self.closing_at.is_some_and(|t| now < t)
            && self.clients.iter().flatten().any(|c| c.response_len != 0)
    }
    pub fn begin_close(&mut self, now: u64, epoll: &Fd) {
        if self.closing_at.is_none() {
            self.closing_at = Some(now.saturating_add(250));
            let _ = syscall::epoll_remove(epoll, &self.listener);
            self.retry = None;
            for slot in &mut self.clients {
                if slot.as_ref().is_some_and(|c| c.response_len == 0) {
                    close_client(epoll, slot);
                }
            }
        }
    }
    pub fn close_deadline(&self) -> Option<u64> {
        self.closing_at
    }
    pub fn close(mut self, epoll: &Fd) {
        let _ = syscall::epoll_remove(epoll, &self.listener);
        for slot in &mut self.clients {
            close_client(epoll, slot);
        }
    }
    pub fn mark_ready(&mut self) {
        self.ready = true;
    }
    pub fn tick(
        &mut self,
        now: u64,
        epoll: &Fd,
        manager: &mut Manager<'_>,
        log: &Logger,
        power: &mut Option<Request>,
    ) -> Option<u64> {
        if power.is_some() || manager.shutting_down() {
            self.begin_close(now, epoll);
        }
        if self.retry.is_some_and(|t| now >= t) {
            if syscall::epoll_add(epoll, &self.listener, TOKEN).is_ok() {
                self.retry = None;
                self.ready = true;
            } else {
                self.retry = Some(now.saturating_add(limits::IPC_RETRY_MS));
            }
        }
        if !core::mem::take(&mut self.ready) {
            let mut next = self.retry.or(self.closing_at.filter(|&t| t > now));
            for slot in &mut self.clients {
                if slot.as_ref().is_some_and(|c| now >= c.deadline) {
                    close_client(epoll, slot);
                }
                if let Some(c) = slot {
                    next = Some(next.map_or(c.deadline, |d| d.min(c.deadline)));
                }
            }
            return next;
        }
        for _ in 0..limits::IPC_CLIENTS {
            if self.retry.is_some() || self.closing_at.is_some() {
                break;
            }
            let fd = match syscall::accept(&self.listener) {
                Ok(fd) => fd,
                Err(Errno::EINTR) => continue,
                Err(Errno::ENFILE | Errno::EMFILE | Errno::ENOMEM | Errno::ENOBUFS) => {
                    if syscall::epoll_remove(epoll, &self.listener).is_ok() {
                        self.retry = Some(now.saturating_add(limits::IPC_RETRY_MS));
                    }
                    break;
                }
                Err(_) => break,
            };
            if let Ok(uid) = syscall::peer_uid(&fd) {
                let nonroot = self.clients.iter().flatten().filter(|c| c.uid != 0).count();
                if uid != 0
                    && nonroot >= limits::IPC_CLIENTS.saturating_sub(limits::IPC_ROOT_RESERVED)
                {
                    continue;
                }
                if let Some(slot) = self.clients.iter_mut().find(|c| c.is_none())
                    && syscall::epoll_add(epoll, &fd, TOKEN).is_ok()
                {
                    *slot = Some(Client {
                        fd,
                        uid,
                        deadline: now.saturating_add(limits::IPC_TIMEOUT_MS),
                        response: [0; p::MAX],
                        response_len: 0,
                    });
                }
            }
        }
        let mut next = self.retry.or(self.closing_at.filter(|&t| t > now));
        let mut processed = 0;
        let start = self.cursor;
        for offset in 0..limits::IPC_CLIENTS {
            let index = (start + offset) % limits::IPC_CLIENTS;
            let slot = &mut self.clients[index];
            let Some(client) = slot else { continue };
            if now >= client.deadline {
                close_client(epoll, slot);
                continue;
            }
            next = Some(next.map_or(client.deadline, |d: u64| d.min(client.deadline)));
            if processed >= limits::IPC_BUDGET {
                continue;
            }
            if client.response_len == 0 {
                let mut input = [0; p::MAX];
                match syscall::recv_packet(&client.fd, &mut input) {
                    Ok(n) if n != 0 => {
                        let mut body = [0u8; p::MAX - p::HEADER];
                        let (code, cursor, len) = dispatch(
                            &input[..n],
                            client.uid,
                            DispatchContext {
                                now,
                                manager,
                                epoll,
                                log,
                                power,
                            },
                            &mut body[p::REPLY_HEADER..],
                        );
                        body[..4].copy_from_slice(&code.to_le_bytes());
                        body[4..8].copy_from_slice(&cursor.to_le_bytes());
                        let Some(n) = p::encode(
                            &mut client.response,
                            p::REPLY,
                            &body[..p::REPLY_HEADER + len],
                        ) else {
                            close_client(epoll, slot);
                            continue;
                        };
                        client.response_len = n;
                    }
                    Err(Errno::EAGAIN | Errno::EINTR) => continue,
                    _ => {
                        close_client(epoll, slot);
                        continue;
                    }
                }
            }
            processed += 1;
            self.cursor = (index + 1) % limits::IPC_CLIENTS;
            match syscall::send_packet(&client.fd, &client.response[..client.response_len]) {
                Ok(()) => close_client(epoll, slot),
                Err(Errno::EAGAIN | Errno::EINTR) => {
                    // A seqpacket send is atomic. Retry only the response, never the request.
                    if syscall::epoll_watch(
                        epoll,
                        &client.fd,
                        TOKEN,
                        yaid_common::abi::EPOLLOUT,
                        true,
                    )
                    .is_err()
                    {
                        close_client(epoll, slot);
                    }
                }
                Err(_) => close_client(epoll, slot),
            }
        }
        next
    }
}
fn close_client(epoll: &Fd, slot: &mut Option<Client>) {
    if let Some(c) = slot.take() {
        let _ = syscall::epoll_remove(epoll, &c.fd);
    }
}
struct DispatchContext<'a, 'cfg> {
    now: u64,
    manager: &'a mut Manager<'cfg>,
    epoll: &'a Fd,
    log: &'a Logger,
    power: &'a mut Option<Request>,
}
fn dispatch(
    packet: &[u8],
    uid: u32,
    context: DispatchContext<'_, '_>,
    out: &mut [u8],
) -> (u32, u32, usize) {
    let DispatchContext {
        now,
        manager,
        epoll,
        log,
        power,
    } = context;
    let error = |out: &mut [u8], msg: &str| {
        let n = msg.len().min(out.len());
        out[..n].copy_from_slice(&msg.as_bytes()[..n]);
        (1, p::END, n)
    };
    let Some((op, body)) = p::decode(packet) else {
        return error(out, "invalid protocol packet");
    };
    if !p::read_only(op) && uid != 0 {
        return error(out, "permission denied");
    }
    if (power.is_some() || manager.shutting_down()) && !p::read_only(op) {
        return error(out, "shutdown in progress");
    }
    match op {
        p::LIST | p::LIST_JSON => {
            let Some(cursor) = p::cursor(body) else {
                return error(out, "invalid cursor");
            };
            let mut i = cursor as usize;
            if i > manager.count() {
                return error(out, "invalid cursor");
            }
            let mut n = 0;
            while i < manager.count() {
                let mut row = TextBuffer::<512>::new();
                if op == p::LIST_JSON {
                    if i != 0 {
                        let _ = row.write_str(",");
                    }
                    manager.json_status(i, &mut row);
                } else {
                    manager.status(i, &mut row);
                }
                if row.truncated() {
                    return error(out, "status exceeds buffer");
                }
                let b = row.as_bytes();
                if n + b.len() > out.len() {
                    break;
                }
                out[n..n + b.len()].copy_from_slice(b);
                n += b.len();
                i += 1;
            }
            (
                0,
                if i == manager.count() {
                    p::END
                } else {
                    i as u32
                },
                n,
            )
        }
        p::LOGS => {
            let Some(cursor) = p::cursor(body) else {
                return error(out, "invalid cursor");
            };
            if !cfg!(feature = "log-history") {
                return error(out, "log history not built");
            }
            let (next, n) = log.history(cursor, out, uid == 0);
            (0, next, n)
        }
        p::STATUS | p::STATUS_JSON | p::SERVICE_STATE | p::START | p::STOP | p::RESTART => {
            let Ok(name) = str::from_utf8(body) else {
                return error(out, "invalid service name");
            };
            if name.len() > limits::NAME_BYTES || name.is_empty() {
                return error(out, "invalid service name");
            }
            let Some(id) = manager.find(name) else {
                return error(out, "service not found");
            };
            if op == p::SERVICE_STATE {
                let state = manager.observed_state(id);
                out[..state.len()].copy_from_slice(state);
                return (0, p::END, state.len());
            }
            if matches!(op, p::STATUS | p::STATUS_JSON) {
                let mut row = TextBuffer::<1024>::new();
                if op == p::STATUS_JSON {
                    manager.json_status(id, &mut row);
                    let _ = row.write_str("\n");
                } else {
                    manager.detail(id, now, &mut row);
                }
                if row.truncated() {
                    return error(out, "status exceeds buffer");
                }
                let bytes = row.as_bytes();
                out[..bytes.len()].copy_from_slice(bytes);
                return (0, p::END, bytes.len());
            }
            let result = if op == p::START {
                manager.request_start(id, now, log)
            } else {
                manager.request_stop(id, now, op == p::RESTART, epoll, log)
            };
            if let Err(e) = result {
                return error(out, e);
            }
            out[..9].copy_from_slice(b"Accepted\n");
            (0, p::END, 9)
        }
        p::RELOAD if body.is_empty() => {
            if let Err(e) = manager.reload(log) {
                return error(out, e);
            }
            out[..9].copy_from_slice(b"Accepted\n");
            (0, p::END, 9)
        }
        p::REBOOT | p::POWEROFF | p::HALT if body.is_empty() || body == b"force" => {
            *power = Some(Request {
                action: match op {
                    p::REBOOT => Power::Reboot,
                    p::POWEROFF => Power::Poweroff,
                    _ => Power::Halt,
                },
                force: body == b"force",
            });
            out[..9].copy_from_slice(b"Accepted\n");
            (0, p::END, 9)
        }
        _ => error(out, "unknown operation or invalid payload"),
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = syscall::unlink_socket(p::SOCKET);
    }
}
