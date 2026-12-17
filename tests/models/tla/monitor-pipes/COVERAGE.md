# Guest monitor pipe lifetime

[MonitorPipes.tla](MonitorPipes.tla) follows one startup pipe while a second
operation forks a monitor and its workload. The agent and the launching
process own the original writers. A fork inherits a writer only if its
parent still holds one. The child releases the inherited copy on exec or
exit. A monitor waits without executing a program, so it must explicitly
release its copy.

## Executable boundary

In the [Linux container implementation](../../../../packages/hack-vm-agent/src/container.rs),
start reports the workload PID before waiting. Run and exec have no such PID
report. All three paths call `wait_for_workload`. It calls `close_fork_fds_from`
before waiting and propagates the child result via `decode_wait_status`.
The regression
`waiting_monitor_releases_a_sibling_startup_pipe_before_its_workload_exits`
holds the child alive until the parent checks EOF and verifies the exit code.
`monitor_fallback_bounds_even_an_unlimited_file_table` checks the fallback limit.

## Checked bounds

TLC 1.7.4 on Temurin 17.0.20+8 explored 213 states at depth 10.
`AvailableWhileLive` requires EOF to be available once the original writers
have closed and the other workload has executed. `NoMonitorWriter` excludes
a waiting monitor from the writer set. `ReportFirst`, `OnlyEOF` and
`PreserveStatus` check ordering, the EOF observation and the terminal result.

| Control | Deliberate change | Expected violation |
| --- | --- | --- |
| negative | Keep the inherited writer while waiting | AvailableWhileLive |
| report | Wait before the required PID report | ReportFirst |
| early | Report EOF while the child still has its writer | OnlyEOF |
| status | Report success for a failed child | PreserveStatus |

This model assumes private descriptor tables, successful close operations,
a successful report when required, and one exit per child. It abstracts
interrupted waits as stuttering. It omits fork failure, exact error codes,
kernel scheduling and wall time. When the kernel refuses `close_range`, the
fallback assumes descriptors below the smaller of the hard file limit and
1,048,576. Descriptor values and that kernel boundary require execution tests.
