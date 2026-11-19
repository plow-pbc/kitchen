# Peer reply-loop fix

`ticket sous --reply-to ID` records the answered ticket and emits an answer marker,
without the “Reply when ready” invitation. Ordinary peer tickets supply the exact
reply command. The sous prompt explicitly says an answer to its own ticket is not
new work and must not be answered or acknowledged with another ticket.

Live Claude 2.1.328 check under `~/.kitchen-poc/k2rp`:

- Ping's sous issued ticket `9b309448` to pong.
- Pong ran `kitchen ticket sous --kitchen 'ping' --reply-to 9b309448 "PONG"`,
  producing reply `a41868dc`.
- Ping reported the answer to the head chef and explicitly declined to answer it.
- Both agents finished idle; exactly one request and one correlated reply remained,
  with no new ticket during a further ten seconds. Neither generated a Stop report.

[Ping pane](chunk-2-peer-replies/ping-pane.txt),
[pong pane](chunk-2-peer-replies/pong-pane.txt),
[ping history](chunk-2-peer-replies/ping.json),
[pong history](chunk-2-peer-replies/pong.json).
Ping initially tried the cook syntax, got an actionable error, and corrected it;
that failed attempt created no ticket. No cooks were hired by either sous.

The regression was red before implementation (`--reply-to` was unrecognized).
It now verifies reply correlation and the absence of the reply invitation.
`just test`: fmt/clippy passed; 19 unit and 18 integration tests passed (one live-host
test intentionally ignored). Both scratch kitchens closed; no scratch sockets remain.
