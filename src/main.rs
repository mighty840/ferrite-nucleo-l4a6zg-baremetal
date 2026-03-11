//! Bare-metal ferrite-sdk example for the STM32 Nucleo-L4A6ZG.
//!
//! No async framework — just cortex-m-rt, a SysTick tick counter, and a
//! superloop. Demonstrates device key provisioning, metric collection, and
//! chunk encoding on a real Cortex-M4 target.
//!
//! Chunks are logged over RTT and can be forwarded to the ferrite-server
//! using the `rtt_bridge.py` script from the Embassy example repo.
//!
//! LEDs:
//!   - LD2 (blue, PB7): triple flash on boot
//!   - LD1 (green, PC7): 1 Hz heartbeat

#![no_std]
#![no_main]

use core::cell::Cell;
use core::ptr;

use cortex_m::peripheral::syst::SystClkSource;
use cortex_m_rt::{entry, exception};
use critical_section::Mutex;
use ferrite_sdk::{RamRegion, SdkConfig};

use defmt_rtt as _;
use panic_probe as _;

// ---------------------------------------------------------------------------
// Interrupt vector table (STM32L4A6ZG has 91 IRQs, positions 0..90)
// ---------------------------------------------------------------------------

extern "C" {
    fn DefaultHandler();
}

#[link_section = ".vector_table.interrupts"]
#[no_mangle]
pub static __INTERRUPTS: [unsafe extern "C" fn(); 91] = [DefaultHandler; 91];

// ---------------------------------------------------------------------------
// Build ID (injected by build.rs)
// ---------------------------------------------------------------------------

mod build_id {
    pub fn get() -> u64 {
        env!("FERRITE_BUILD_ID").parse().unwrap_or(0)
    }
}

// ---------------------------------------------------------------------------
// SysTick tick counter (1 ms resolution)
// ---------------------------------------------------------------------------

static TICK_MS: Mutex<Cell<u64>> = Mutex::new(Cell::new(0));

/// Returns the current tick count in milliseconds.
fn ticks_ms() -> u64 {
    critical_section::with(|cs| TICK_MS.borrow(cs).get())
}

#[exception]
fn SysTick() {
    critical_section::with(|cs| {
        let t = TICK_MS.borrow(cs);
        t.set(t.get().wrapping_add(1));
    });
}

// ---------------------------------------------------------------------------
// Raw GPIO helpers
// ---------------------------------------------------------------------------

const RCC_AHB2ENR: *mut u32 = 0x4002_104C as *mut u32;

const GPIOB_BASE: u32 = 0x4800_0400;
const GPIOC_BASE: u32 = 0x4800_0800;

/// Configure a GPIO pin as a general-purpose output (push-pull, low speed).
///
/// `port_base` is the GPIO port base address (e.g. `GPIOB_BASE`).
/// `pin` is the pin number (0..15).
fn gpio_init_output(port_base: u32, pin: u8) {
    let moder = port_base as *mut u32; // offset 0x00
    unsafe {
        let val = ptr::read_volatile(moder);
        // Clear the two MODER bits for this pin, then set to 01 (output).
        let mask = !(0b11 << (pin * 2));
        let bits = 0b01 << (pin * 2);
        ptr::write_volatile(moder, (val & mask) | bits);
    }
}

/// Set a GPIO pin high.
fn gpio_set(port_base: u32, pin: u8) {
    let bsrr = (port_base + 0x18) as *mut u32;
    unsafe {
        ptr::write_volatile(bsrr, 1 << pin);
    }
}

/// Set a GPIO pin low.
fn gpio_clear(port_base: u32, pin: u8) {
    let bsrr = (port_base + 0x18) as *mut u32;
    unsafe {
        ptr::write_volatile(bsrr, 1 << (pin + 16));
    }
}

// ---------------------------------------------------------------------------
// Reset reason (STM32L4 RCC_CSR register)
// ---------------------------------------------------------------------------

const RCC_CSR: *mut u32 = 0x4002_1094 as *mut u32;

/// Read the STM32L4 reset cause from RCC_CSR and map it to a ferrite
/// `RebootReason`. Clears the flags afterwards (RMVF, bit 23).
fn read_reset_reason() -> ferrite_sdk::RebootReason {
    let csr = unsafe { ptr::read_volatile(RCC_CSR) };

    // Clear reset flags by setting RMVF (bit 23)
    unsafe {
        ptr::write_volatile(RCC_CSR, csr | (1 << 23));
    }

    if csr & (1 << 31) != 0 {
        ferrite_sdk::RebootReason::WatchdogTimeout // WWDGRSTF
    } else if csr & (1 << 30) != 0 {
        ferrite_sdk::RebootReason::WatchdogTimeout // IWDGRSTF
    } else if csr & (1 << 29) != 0 {
        ferrite_sdk::RebootReason::SoftwareReset // SFTRSTF
    } else if csr & (1 << 28) != 0 {
        ferrite_sdk::RebootReason::PowerOnReset // BORRSTF (brownout / POR)
    } else if csr & (1 << 27) != 0 {
        ferrite_sdk::RebootReason::PinReset // PINRSTF
    } else if csr & (1 << 26) != 0 {
        ferrite_sdk::RebootReason::SoftwareReset // OBLRSTF (option byte loader)
    } else {
        ferrite_sdk::RebootReason::Unknown
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

#[entry]
fn main() -> ! {
    let cp = cortex_m::Peripherals::take().unwrap();

    // Enable GPIOB and GPIOC clocks (RCC AHB2ENR bits 1 and 2)
    unsafe {
        let val = ptr::read_volatile(RCC_AHB2ENR);
        ptr::write_volatile(RCC_AHB2ENR, val | (1 << 1) | (1 << 2));
    }

    // Configure LED pins as outputs
    gpio_init_output(GPIOB_BASE, 7); // LD2 blue  — PB7
    gpio_init_output(GPIOC_BASE, 7); // LD1 green — PC7

    // Boot indicator: triple blue flash
    for _ in 0..3 {
        gpio_set(GPIOB_BASE, 7);
        cortex_m::asm::delay(400_000); // ~100 ms at 4 MHz
        gpio_clear(GPIOB_BASE, 7);
        cortex_m::asm::delay(400_000);
    }
    cortex_m::asm::delay(1_200_000); // ~300 ms

    // Configure SysTick for 1 ms ticks (4 MHz MSI default clock)
    let mut syst = cp.SYST;
    syst.set_clock_source(SystClkSource::Core);
    syst.set_reload(4_000 - 1); // 4 MHz / 4000 = 1 kHz
    syst.clear_current();
    syst.enable_counter();
    syst.enable_interrupt();

    // Read the reset reason from RCC_CSR before SDK init clears retained RAM
    let reset_reason = read_reset_reason();

    // Initialize ferrite-sdk
    ferrite_sdk::init(SdkConfig {
        device_id: "nucleo-l4a6zg-01",
        firmware_version: env!("CARGO_PKG_VERSION"),
        build_id: build_id::get(),
        ticks_fn: ticks_ms,
        ram_regions: &[RamRegion {
            start: 0x2000_0000,
            end: 0x2005_0000,
        }],
    });

    // Record the reset reason in retained RAM
    ferrite_sdk::reboot_reason::record_reboot_reason(reset_reason);

    // Provision a device key (persisted in retained RAM across resets)
    let _dk = ferrite_sdk::provision_device_key(0xA3, build_id::get() as u32);
    defmt::info!(
        "boot ok, device_key={:08x}, reset_reason={:?}",
        ferrite_sdk::device_key::device_key().unwrap_or(0),
        reset_reason as u8,
    );

    // Main superloop: 1 Hz heartbeat with metric collection and chunk encoding
    let mut counter: u32 = 0;
    let mut next_tick: u64 = ticks_ms() + 1000;

    loop {
        // Wait for the next 1-second boundary
        while ticks_ms() < next_tick {
            cortex_m::asm::wfi();
        }
        next_tick += 1000;

        counter += 1;

        // Green LED heartbeat: 100 ms on
        gpio_set(GPIOC_BASE, 7);
        let led_off_tick = ticks_ms() + 100;

        // Record metrics
        let _ = ferrite_sdk::metric_increment!("loop_count");
        let _ = ferrite_sdk::metric_gauge!("uptime_seconds", counter);

        // Encode heartbeat chunk (blue LED on during encoding)
        gpio_set(GPIOB_BASE, 7);
        let mut buf: [u8; 256] = [0u8; 256];
        let mut len: usize = 0;
        ferrite_sdk::sdk::with_sdk(|state| {
            let uptime = ferrite_sdk::metrics::ticks();
            let dk = ferrite_sdk::device_key::device_key().unwrap_or(0);
            state.encoder.encode_heartbeat(
                uptime,
                0,
                state.metrics.len() as u32,
                state.trace.frames_lost(),
                dk,
                |chunk| {
                    buf[..chunk.len()].copy_from_slice(chunk);
                    len = chunk.len();
                },
            );
        });
        if len > 0 {
            defmt::info!("CHUNK:{=[u8]:x}", &buf[..len]);
        }

        // Encode metric chunks every 5 seconds
        if counter % 5 == 0 {
            ferrite_sdk::sdk::with_sdk(|state| {
                state.encoder.encode_metrics(state.metrics.iter(), |chunk| {
                    defmt::info!("CHUNK:{=[u8]:x}", chunk);
                });
            });
        }
        gpio_clear(GPIOB_BASE, 7);

        // Wait for LED off time, then turn off green LED
        while ticks_ms() < led_off_tick {
            cortex_m::asm::nop();
        }
        gpio_clear(GPIOC_BASE, 7);

        if counter % 10 == 0 {
            defmt::info!("iteration {}", counter);
        }
    }
}
