"""Run a command as the foreground job of a real terminal and press Ctrl-C once.

usage: terminal-interrupt-pty.py <ready> <seconds> <command> [argument...]

<ready> is `file:<path>` (the file exists) or `output:<text>` (the terminal
showed the text).

The command gets a new pseudo-terminal as its controlling terminal. Once it is
ready, one Ctrl-C byte is written to the terminal, exactly as a keyboard does:
the kernel then signals the terminal's foreground process group, whichever
process holds it at that moment. Prints one JSON line with the command's exit
code and everything the terminal showed.
"""
import json
import os
import pathlib
import pty
import select
import signal
import sys
import time


def main():
    kind, _, value = sys.argv[1].partition(':')
    if kind not in ('file', 'output') or not value:
        raise SystemExit('ready must be file:<path> or output:<text>')

    def ready(shown):
        if kind == 'file':
            return pathlib.Path(value).exists()
        return value.encode() in shown

    seconds = float(sys.argv[2])
    command = sys.argv[3:]
    child, terminal = pty.fork()
    if child == 0:
        os.execvp(command[0], command)
    shown = bytearray()
    deadline = time.monotonic() + seconds
    pressed = False
    code = None
    while time.monotonic() < deadline:
        readable, _, _ = select.select([terminal], [], [], 0.05)
        if readable:
            try:
                shown.extend(os.read(terminal, 65536))
            except OSError:
                # The terminal closed: every process holding it has exited.
                pass
        if not pressed and ready(shown):
            os.write(terminal, b'\x03')
            pressed = True
        got, status = os.waitpid(child, os.WNOHANG)
        if got:
            code = os.waitstatus_to_exitcode(status)
            break
    if code is None:
        # Only the process this fixture started; never a group.
        os.kill(child, signal.SIGKILL)
        os.waitpid(child, 0)
    while True:
        readable, _, _ = select.select([terminal], [], [], 0.05)
        if not readable:
            break
        try:
            data = os.read(terminal, 65536)
        except OSError:
            break
        if not data:
            break
        shown.extend(data)
    os.close(terminal)
    print(json.dumps({
        'exit': code,
        'pressed': pressed,
        'output': shown.decode(errors='replace'),
    }))


main()
