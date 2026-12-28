"""Run linked LCM Thumb binaries against the real updater over a Unix socket.

Requires Unicorn 2.1.4. GPIO, UART, SysTick and flash timing are simulated.
"""

import binascii
import os
import select
import socket
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

from unicorn import (
    UC_ARCH_ARM,
    UC_HOOK_MEM_READ,
    UC_HOOK_MEM_WRITE,
    UC_MODE_MCLASS,
    UC_MODE_THUMB,
    Uc,
)
from unicorn.arm_const import UC_ARM_REG_PC, UC_ARM_REG_SP, UC_CPU_ARM_CORTEX_M0

ROM = 0x08000000
RAM = 0x20000000
IWDG = 0x40003000
RCC_CSR = 0x40021024
FLASH = 0x40022000
UART = 0x40013800
GPIO = 0x48000000
TICK = 0xE000E010


def packet(data):
    return (
        bytes([2, len(data)]) + data + struct.pack(">HB", binascii.crc_hqx(data, 0), 3)
    )


def run(
    image,
    expected,
    sender=None,
    cut=False,
    protected=True,
    iwdg_reset=False,
    hold_ms=None,
    expect_iwdg=None,
):
    cpu = Uc(UC_ARCH_ARM, UC_MODE_MCLASS | UC_MODE_THUMB)
    cpu.ctl_set_cpu_model(UC_CPU_ARM_CORTEX_M0)
    for start, size in [
        (ROM, 16384),
        (RAM, 4096),
        (0x1FFFF000, 4096),
        (0x40003000, 4096),
        (0x40012000, 8192),
        (0x40021000, 8192),
        (GPIO, 4096),
        (0xE000E000, 4096),
    ]:
        cpu.mem_map(start, size)
    cpu.mem_write(ROM, image)
    sp, pc = struct.unpack_from("<II", image)
    assert sp == RAM + 2048
    cpu.reg_write(UC_ARM_REG_SP, sp)
    minimum = sp
    app_minimum = sp
    ticks = polls = writes = confirms = 0
    iwdg_enabled = False
    iwdg_pets = 0
    csr_cleared = False
    leds, tx, rx = [], bytearray(), bytearray()
    lckr = {GPIO + 0x1C: [], GPIO + 0x41C: [], GPIO + 0x81C: [], GPIO + 0xC1C: []}
    lckr_read = set()
    on = off = False
    held = hold_ms if hold_ms is not None else (4000 if sender is not None else 1)

    def put(addr, value):
        cpu.mem_write(addr, struct.pack("<I", value))

    def word(addr):
        return int.from_bytes(cpu.mem_read(addr, 4), "little")

    put(0x40021000, 3)
    if iwdg_reset:
        put(RCC_CSR, 1 << 29)
    put(FLASH + 32, 0xFFFF0000 if protected else 0xFFFFFFFF)

    def read(_, access, addr, size, value, user):
        nonlocal ticks
        if addr == TICK:
            ticks += 1
            put(addr, 0x10005 if not rx or ticks % 12 == 0 else 5)
        elif addr == GPIO + 0x810:
            put(addr, 0 if ticks < held or polls > 25 else 8)
        elif addr == UART + 28:
            put(addr, 0x80 | (32 if rx else 0))
        elif addr == UART + 36:
            put(addr, rx.pop(0))
        elif addr == FLASH + 12 or addr == FLASH + 16:
            put(addr, 0)
        elif addr in lckr:
            lckr_read.add(addr)
            put(addr, 0x0001FFFF if lckr[addr] == [0x0001FFFF, 0x0000FFFF, 0x0001FFFF] else 0)

    def write(_, access, addr, size, value, user):
        nonlocal minimum, app_minimum, polls, writes, confirms, on, off
        nonlocal iwdg_enabled, iwdg_pets, csr_cleared
        if RAM <= addr < RAM + 4096:
            minimum = min(minimum, cpu.reg_read(UC_ARM_REG_SP))
            if ROM + 8192 <= cpu.reg_read(UC_ARM_REG_PC) < ROM + 16384:
                app_minimum = min(app_minimum, cpu.reg_read(UC_ARM_REG_SP))
            assert addr + size <= RAM + 2048 and minimum >= RAM + 256, hex(minimum)
        elif addr == RCC_CSR and (value & (1 << 24)):
            csr_cleared = True
        elif addr == IWDG:
            if ROM <= cpu.reg_read(UC_ARM_REG_PC) < ROM + 8192 and value == 0xCCCC:
                iwdg_enabled = True
            elif ROM + 8192 <= cpu.reg_read(UC_ARM_REG_PC) < ROM + 16384:
                assert value == 0xAAAA, hex(value)
                iwdg_pets += 1
        elif addr == FLASH + 16 and value == 0x42:
            dest = word(FLASH + 20)
            assert ROM + 8192 + 4096 * expected <= dest < ROM + 12288 + 4096 * expected
            cpu.mem_write(dest, b"\xff" * 128)
        elif ROM <= addr < ROM + 16384:
            assert ROM + 8192 + 4096 * expected <= addr < ROM + 12288 + 4096 * expected
            assert RAM <= cpu.reg_read(UC_ARM_REG_PC) < RAM + 256
            assert word(FLASH + 16) == 1 and size == 2
            writes += 1
            if cut and writes == 2001:
                cpu.emu_stop()
        elif addr == GPIO + 24 and value == 6:
            on = True
        elif addr in lckr:
            assert ROM <= cpu.reg_read(UC_ARM_REG_PC) < ROM + 8192
            lckr[addr].append(value)
        elif addr in (GPIO + 24, GPIO + 40) and value == 2:
            if ROM + 8192 <= cpu.reg_read(UC_ARM_REG_PC) < ROM + 16384:
                leds.append(addr)
        elif addr == GPIO + 40 and value == 4:
            assert polls == 56
            off = True
            cpu.emu_stop()
        elif addr == UART + 40:
            tx.append(value)
            if len(tx) < 2 or len(tx) != tx[1] + 5:
                return
            assert packet(tx[2:-3]) == tx
            if tx[2:5] == bytes([36, 101, 24]):
                offset = cpu.reg_read(UC_ARM_REG_PC) - ROM
                assert 8192 + expected * 4096 <= offset < 12288 + expected * 4096
                polls += 1
                rx.extend(
                    packet(
                        bytes([36, 101, 24, 11, 0, 0, 0, 0, 0, 0, 2, 88, 90, 15, 50])
                    )
                )
            else:
                assert sender is not None and tx[2:7] == b"\x24\xf5PV\x01"
                if tx[8] == 255:
                    assert len(tx) == 48, len(tx)
                    confirms += 1
                    try:
                        os.write(sender, tx)
                    except BrokenPipeError:
                        pass
                else:
                    assert len(tx) == 16, len(tx)
                    os.write(sender, tx)
                    while len(rx) < 176:
                        assert select.select([sender], [], [], 2)[0], "sender timeout"
                        data = os.read(sender, 176 - len(rx))
                        assert data
                        rx.extend(data)
            tx.clear()

    cpu.hook_add(UC_HOOK_MEM_READ, read, begin=0x40000000, end=0xE000FFFF)
    cpu.hook_add(UC_HOOK_MEM_WRITE, write)
    cpu.emu_start(pc, 0, count=30000000)
    print(
        f"slot {expected}, polls {polls}, halfword writes {writes}, "
        f"iwdg {int(iwdg_enabled)} (pets {iwdg_pets}), "
        f"observed stack {sp - minimum} B, app {sp - app_minimum} B"
    )
    if cut:
        assert writes == 2001
    else:
        assert on and off
        assert csr_cleared
        if expect_iwdg is not None:
            assert iwdg_enabled == expect_iwdg, (iwdg_enabled, expect_iwdg)
        assert iwdg_pets >= polls
        for reg, seq in lckr.items():
            assert seq == [0x0001FFFF, 0x0000FFFF, 0x0001FFFF], (hex(reg), seq)
            assert reg in lckr_read, hex(reg)
        assert leds[:-1] == [
            GPIO + (40 if (i % 20) < 10 else 24) for i in range(polls)
        ]
        assert leds[-1] == GPIO + 24
        assert writes == (2048 if sender is not None and protected else 0)
        assert confirms == (3 if sender is not None and protected else 0)
    return bytes(cpu.mem_read(ROM, 16384))


def update_over_socket(tmp, tool, factory, a, b, current, version, target, cut):
    path = f"{tmp}/s{version}_{int(cut)}"
    server = socket.socket(socket.AF_UNIX)
    server.bind(path)
    server.listen()
    server.settimeout(3)
    command = [tool, "ota", "uart", factory, str(version), a, b, "unix:" + path]
    with subprocess.Popen(
        command, stderr=subprocess.DEVNULL if cut else None
    ) as child:
        try:
            conn, _ = server.accept()
            with conn:
                updated = run(current, target, conn.fileno(), cut)
            result = child.wait(timeout=3)
            assert (result != 0) == cut
        finally:
            server.close()
            if child.poll() is None:
                child.terminate()
    return updated


def main(tool, loader, a, b):
    with tempfile.TemporaryDirectory() as tmp:
        factory = Path(tmp) / "private.bin"
        subprocess.run([tool, "bundle", "create", loader, "1", a, b, factory], check=True)
        original = factory.read_bytes()
        initial = run(original, 0, expect_iwdg=False)
        assert initial == original
        unprotected = run(original, 0, sender=-1, protected=False, expect_iwdg=False)
        assert unprotected == original
        current = original
        for version, target, cut in [(2, 1, True), (2, 1, False), (3, 0, False)]:
            current = update_over_socket(
                tmp, tool, factory, a, b, current, version, target, cut
            )
            rebooted = run(current, 0 if cut else target, expect_iwdg=not cut)
            assert rebooted == current

        # With both slot 0 (v3) and slot 1 (v2) valid, IWDG crash reset and
        # 1.5..3.5s button hold both fall back to older slot 1 without IWDG.
        assert run(current, 1, iwdg_reset=True, expect_iwdg=False) == current
        assert run(current, 1, hold_ms=2000, expect_iwdg=False) == current

        # Exercise u32::MAX -> 1 wraparound update and reboot selection.
        max_factory = Path(tmp) / "max.bin"
        subprocess.run(
            [tool, "bundle", "create", loader, str(0xFFFF_FFFF), a, b, max_factory],
            check=True,
        )
        max_current = max_factory.read_bytes()
        wrapped = update_over_socket(
            tmp, tool, max_factory, a, b, max_current, 1, 1, False
        )
        rebooted = run(wrapped, 1, expect_iwdg=True)
        assert rebooted == wrapped


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("assertions must be enabled")
    main(*sys.argv[1:])
