# ferrite-nucleo-l4a6zg-baremetal

Bare-metal example firmware demonstrating the [ferrite-sdk](https://github.com/mighty840/ferrite-sdk)
on an STM32 Nucleo-L4A6ZG (Nucleo-144) board **without any async framework**.

No Embassy, no RTIC — just `cortex-m-rt`, a SysTick-based tick counter, and a
superloop. The firmware provisions a device key, collects metrics (`loop_count`,
`uptime_seconds`), reads the STM32L4 reset reason, encodes heartbeat and metric
chunks, and streams them over RTT to the host. A Python bridge script forwards
the chunks to the ferrite-server for display on the dashboard.

## Hardware

| Item | Value |
|------|-------|
| Board | [NUCLEO-L4A6ZG](https://www.st.com/en/evaluation-tools/nucleo-l4a6zg.html) |
| MCU | STM32L4A6ZGTx — Cortex-M4F, 1 MB Flash, 320 KB RAM |
| Target | `thumbv7em-none-eabihf` |
| Debug probe | Onboard ST-LINK/V2.1 |
| LD1 (green, PC7) | 1 Hz heartbeat (100 ms on, 900 ms off) |
| LD2 (blue, PB7) | Triple flash on boot; blinks during chunk encoding |

## Prerequisites

```bash
# Rust embedded toolchain
rustup target add thumbv7em-none-eabihf

# probe-rs for flashing and RTT
cargo install probe-rs-tools

# Python bridge dependencies
pip install requests
```

**USB permissions (Linux):** If `probe-rs` fails with "Permission denied", add udev
rules for ST-LINK:

```bash
# /etc/udev/rules.d/69-probe-rs.rules
SUBSYSTEM=="usb", ATTR{idVendor}=="0483", ATTR{idProduct}=="374b", MODE="0666"
```

Then reload: `sudo udevadm control --reload-rules && sudo udevadm trigger`

## Quick start

```bash
# 1. Clone (ferrite-sdk must be at ../iotai_sdk/ferrite-sdk)
git clone <this-repo-url>
cd ferrite-nucleo-l4a6zg-baremetal

# 2. Build
cargo build --release

# 3. Flash and run (shows defmt logs via RTT)
cargo run --release

# 4. In another terminal, start ferrite-server
cd ../iotai_sdk && cargo run -p ferrite-server

# 5. Run the RTT bridge to forward chunks to the server
python3 rtt_bridge.py
```

## Project layout

```
src/main.rs            Firmware entry point (bare-metal superloop, no_std)
memory.x               Linker script: Flash, RAM, and retained-RAM regions
build.rs               Copies memory.x to OUT_DIR, generates FERRITE_BUILD_ID
rtt_bridge.py          Host-side script: RTT capture -> HTTP POST to ferrite-server
.cargo/config.toml     Build target, probe-rs runner, defmt linker flags
```

## How it works

1. **Boot** — `cortex-m-rt` initializes the MCU at the default 4 MHz MSI clock.
   GPIO clocks are enabled via raw RCC register writes. Blue LED flashes 3 times
   using `cortex_m::asm::delay()`.

2. **SysTick** — The SysTick timer is configured with a reload value of 3999
   (4 MHz / 4000 = 1 kHz), giving a 1 ms tick. The `SysTick` exception handler
   increments a global `critical_section::Mutex<Cell<u64>>` counter. The `ticks_ms()`
   function reads this counter in a critical section and is passed to ferrite-sdk
   as the monotonic time source.

3. **Reset reason** — The STM32L4 RCC_CSR register is read to determine why the
   MCU reset (power-on, pin reset, watchdog, software reset, etc.). The flags are
   mapped to ferrite-sdk's `RebootReason` enum and recorded in retained RAM. The
   RMVF bit is set to clear the flags for the next reset.

4. **SDK init** — ferrite-sdk is configured with a device ID, firmware version,
   tick function, and a retained-RAM region at the top of SRAM for persisting data
   across resets.

5. **Device key** — `provision_device_key(0xA3, seed)` creates a 32-bit key
   (`A3xxxxxx`) stored in retained RAM. The key survives resets and identifies the
   device in every heartbeat.

6. **Main superloop** (1 Hz) — the loop uses `cortex_m::asm::wfi()` to sleep until
   the tick counter reaches the next 1-second boundary. Each iteration:
   - Turns on the green LED (heartbeat)
   - Increments `loop_count` (counter metric)
   - Sets `uptime_seconds` (gauge metric) to the elapsed seconds
   - Encodes a heartbeat chunk (~34 bytes: device key, uptime, metric count)
   - Every 5 s, encodes a metric chunk with all current metric values
   - Logs chunks as hex over RTT (`defmt::info!("CHUNK:...")`)
   - Turns off the green LED after 100 ms

7. **Bridge** — `rtt_bridge.py` runs `probe-rs run`, parses `CHUNK:[...]` lines from
   the RTT output, decodes the hex into binary, and POSTs each chunk to the
   ferrite-server's `/ingest/chunks` endpoint.

## RTT bridge usage

```bash
# Default: localhost:4000, admin/admin auth
python3 rtt_bridge.py

# Custom server
python3 rtt_bridge.py --server http://192.168.1.100:4000

# Custom auth
python3 rtt_bridge.py --user myuser --password mypass
```

The bridge flashes the firmware, captures RTT output, and forwards chunks in real time.
Press Ctrl+C to stop.

## Registering the device on the server

Before the dashboard shows the device by name, register it:

```bash
curl -u admin:admin -X POST http://localhost:4000/devices/register \
  -H "Content-Type: application/json" \
  -d '{"device_key": "A3B15569", "name": "Nucleo-L4A6ZG (bare-metal)", "tags": "stm32,nucleo,baremetal"}'
```

The device key is logged at boot (`boot ok, device_key=a3b15569`). Once registered,
incoming heartbeats with that key automatically set the device status to "online".

## Known issues and pitfalls

### No async: all delays are blocking

Unlike the Embassy example, this firmware has no async runtime. The main loop uses
`wfi()` (wait for interrupt) to sleep between iterations, which is power-efficient,
but all LED timing within an iteration is blocking. The 100 ms green LED pulse is
timed by polling the tick counter.

### SysTick overflow

The tick counter is a 64-bit integer incremented every millisecond. It would take
over 584 million years to overflow, so this is not a practical concern.

### GPIO raw access: no type safety

GPIO pins are configured via raw pointer writes to memory-mapped registers. There is
no compile-time guarantee that the correct port/pin is used. Double-check pin numbers
against the Nucleo-L4A6ZG user manual (UM2179):
- LD1 (green) = PC7
- LD2 (blue) = PB7

### UploadManager stack overflow

The SDK's `UploadManager::upload_async()` allocates ~8 KB on the stack
(`heapless::Vec<heapless::Vec<u8, 256>, 32>`). This overflows the default Cortex-M
stack. The firmware works around this by calling `state.encoder.encode_heartbeat()`
directly with a single `[u8; 256]` buffer.

### memory.x and the RETAINED section

The custom `memory.x` carves out 1 KB at the top of SRAM (0x2004FC00..0x20050000)
for ferrite-sdk's retained RAM. The `build.rs` copies this file to `OUT_DIR` so the
cortex-m-rt linker script finds it. Do not use any other crate that provides its own
`memory.x` (e.g. enabling `memory-x` on an embassy-stm32 dependency).

### Default 4 MHz MSI clock

The STM32L4A6ZG boots with the 4 MHz MSI oscillator. The SysTick reload value
(3999) assumes this clock speed. If you reconfigure the system clock (e.g. to
80 MHz via PLL), you must update the SysTick reload value accordingly:
`reload = clock_hz / 1000 - 1`.

### defmt version mismatch

`defmt 0.3.100` is a shim for `defmt 1.0`. Newer versions of `probe-rs` may fail to
parse the defmt section format. If you see defmt decoding errors, pin `defmt = "=0.3.10"`
in Cargo.toml.

## License

Same license as ferrite-sdk.
