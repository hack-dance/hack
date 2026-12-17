# Early response while the client is uploading

A direct stack service can reject a request before the client finishes
sending it. On an upload write failure the response path stays open. Once
the response has drained, closing the client socket immediately can still
reset the connection if the socket holds unread data.

| Model step | Implementation in `packages/hack-vmm/src/stack_runner.rs` |
| --- | --- |
| `Relay` | `ProxyHalf::step` distinguishes a closed source from a failed destination write. `ProxyConn::keep_after_relay` waits for the response path to finish. Only a rejected upload with a working response path enters the drain. |
| `Drain` | The reactor polls just the TCP input for this connection. `drain_upload` consumes at most one shared buffer per turn and keeps the original deadline. |
| `ClientEOF` | A zero-length read retires the slot. Both descriptors stay in the connection limit until retirement. |
| `Tick` | The poll timeout uses the earliest drain or accept deadline. The reactor checks expiration even when no descriptor is ready. |

`Preserve` rules out retiring a pending reply, discarding a rejected
request before EOF or expiry, and extending the drain at each read.
The client either completes the upload or has two abstract chunks left
after rejection. The backend can finish its response first or last.
A failed response cannot be delivered and skips the grace period.
Two ticks stand for the one-second limit after response completion.

TLC 1.7.4 on Java 17 with two workers explores 19 states. The four negative
controls drop the connection immediately, start draining before the reply,
renew the deadline, or miss an idle expiry. The last two controls reach
clean EOF after both reads and expiry without any read.

`port_proxy_preserves_early_backend_response_when_upload_hits_epipe` and
`port_proxy_drains_a_rejected_upload_larger_than_the_tcp_send_queue` use a
real loopback client and a Unix socket backend. They check the complete
HTTP 413 and clean EOF while the client uploads. The smaller state test
also exercises a ready socket at the deadline.

This model covers one connection. It assumes elapsed time is observed by
the reactor. It does not establish scheduler fairness, poll accuracy,
kernel delivery, guest behavior, or progress if the backend never finishes
its reply. A reset, proxy shutdown or expiry can still interrupt the client.
