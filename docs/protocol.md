# Administration protocol v1

Local AF_UNIX SOCK_SEQPACKET at `/run/yaid/control.sock`. One request and
one reply per connection. Maximum complete packet: 4096 bytes. No native
Rust structs on the wire, all integers little-endian. No trailing bytes.

| Offset | Size | Meaning |
|---|---:|---|
| 0 | 4 | ASCII YAID |
| 4 | 2 | Version = 1 |
| 6 | 2 | Opcode |
| 8 | 4 | Payload byte count |
| 12 | variable | Payload |

| Opcode | Operation | Payload | Root required |
|---:|---|---|---|
| 1 | List | u32 cursor, initially 0 | No |
| 2 | Status | UTF-8 service identifier, no NUL | No |
| 3 | Start | same | Yes |
| 4 | Stop | same | Yes |
| 5 | Restart | same | Yes |
| 6 | Reload | empty | Yes |
| 7 | Logs | u32 cursor, initially 0 | No |
| 8 | Reboot | empty or ASCII force | Yes |
| 9 | Poweroff | same | Yes |
| 10 | Halt | same | Yes |

Reply opcode 0x8000. Payload: u32 result (0 success, 1 error), u32 next
cursor (0xffffffff means end), followed by bounded human-readable text.
Request the next page using a new connection. Pages can change between
requests; there is no snapshot or streaming subscription. Status text is
not a frozen machine-readable schema. Successful state changes may be
queued and complete later. Reload is asynchronous: Accepted
means the snapshot worker was launched, not committed. Query logs for
completion. A connection failure does not imply rollback.

Authentication uses SO_PEERCRED at connection establishment. Do not pass
connected administrative sockets to untrusted processes. No remote
transport, session tokens or ancillary descriptor passing are required.
Unknown, malformed or oversized requests are rejected or disconnected.
The client validates root server credentials. Read-only access is local
and intentionally public for manager history; service stderr capture is
root-only and has a separate bounded quota. Do not put secrets in service
identifiers or manager messages. Protocol constants and serialization are in
`crates/common/src/protocol.rs`.

The server retains a pending encoded reply on temporary send failure and retries it
when writable until the client deadline. It does not repeat the operation.
If a connection is lost, check status/logs before retrying a mutation.
`yaau check` is entirely offline and adds no wire operation. Pagination is
still live, not a consistent snapshot; older log records can be evicted.

The client bounds the entire request/page sequence to ten seconds (not
automatic retries of mutations). Blocking output to the calling terminal
can still extend the client process lifetime. At shutdown the listener stops
accepting work, undecoded requests are discarded and encoded replies get
at most 250 ms before remaining-process termination. Log history marks
visible discarded records; unprivileged output does not reveal the private
ring's eviction state. Delivery remains best effort; if the transport fails,
verify operation state before retrying.
