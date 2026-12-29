"""Isolated POSIX TUI driver for release acceptance."""

import asyncio
import fcntl
import os
import pty
import re
import struct
import termios
import unicodedata
from contextlib import asynccontextmanager


@asynccontextmanager
async def pty_process(fx, args, **bindings):
    env = dict(
        HOME=str(fx.home),
        PATH="/usr/bin:/bin",
        NO_PROXY="*",
        no_proxy="*",
        BAIJI_HOOKS="off",
        BAIJI_WEB="off",
        BAIJI_SKILLS="off",
        BAIJI_AGENTS_MD="off",
        TERM="xterm-256color",
        LANG="en_US.UTF-8",
    )
    env.update(bindings)

    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 128, 0, 0))
    os.set_blocking(master, False)

    def attach():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    try:
        try:
            proc = await asyncio.create_subprocess_exec(
                fx.binary, *args,
                cwd=fx.work,
                env=env,
                preexec_fn=attach,
                stdin=slave,
                stdout=slave,
                stderr=slave,
            )
        finally:
            os.close(slave)
        try:
            yield master, proc
        finally:
            if proc.returncode is None:
                proc.kill()
                await asyncio.wait_for(proc.wait(), 5)
    finally:
        os.close(master)


async def terminal(fx, scenario, *, args=(), exit_code=0, quit_command=True, **bindings):
    async with pty_process(fx, args, **bindings) as (master, proc):
        raw = bytearray()

        def read():
            try:
                while data := os.read(master, 65536):
                    raw.extend(data)
            except OSError:
                pass

        async def key(s="", delay=0.16):
            if s:
                os.write(master, s.encode())
            for _ in range(round(delay / 0.02)):
                read()
                await asyncio.sleep(0.02)
            read()

        def shown(needle):
            x = y = 0
            cells = [[" "] * 128 for _ in range(36)]
            for event in re.findall(
                r"\x1b\[[0-9:;?<=>!]*[ -/]*[@-~]|.", raw.decode(errors="replace"), re.DOTALL
            ):
                if event.startswith("\x1b["):
                    if event[-1] in ("H", "f"):
                        coords = [int(n or "1") - 1 for n in event[2:-1].split(";")]
                        y, x = (coords + [0])[:2]
                    if event == "\x1b[2J":
                        cells = [[" "] * 128 for _ in range(36)]
                elif event == "\r":
                    x = 0
                elif event == "\n":
                    y += 1
                elif event.isprintable():
                    if 0 <= x < 128 and 0 <= y < 36:
                        cells[y][x] = event
                    width = 2 if unicodedata.east_asian_width(event) in ("W", "F") else 1
                    if width == 2 and 0 <= y < 36 and 0 <= x + 1 < 128:
                        cells[y][x + 1] = ""
                    x += width
            snapshot = "\n".join("".join(line).strip() for line in cells)
            if needle.replace(" ", "") not in snapshot.replace(" ", ""):
                raise AssertionError((needle, snapshot[:1350]))

        for _ in range(80):
            await key("", 0.08)
            if b"\x1b[?u" in raw:
                await key("\x1b[?1;2c", 0.42)
                break
        await scenario(key, shown, raw)
        if quit_command:
            await key("/quit\r", 0.35)
        result = await asyncio.wait_for(proc.wait(), 5)
        assert result == exit_code, (result, exit_code)
