//! rusty-vdp test firmware for the Agon's ESP32.

use agon_hal::AgonHAL;
use agon_hal::mem::{CapsBuffer, MemRegion};
#[cfg(feature = "startup_mode")]
use vdp_core::video::VideoMode;
use vdp_core::{RustyVdp, VERSION, debug_log};

fn main() {
    let mut vdp: RustyVdp<AgonHAL> = RustyVdp::new();
    debug_log!(vdp, "rusty-vdp {} (Agon HAL)\r\n", VERSION);
    debug_log!(vdp, "DBGSerial OK\r\n");

    memory_report(&mut vdp);
    #[cfg(feature = "bench-probe")]
    bench_probe(&mut vdp);
    boot(&mut vdp);

    vdp.serve();
}

/// Boot in mode 0, or with the `startup_mode` feature, in the mode
/// numbered by the `STARTUP_MODE` environment variable at build time.
fn boot(vdp: &mut RustyVdp<AgonHAL>) {
    #[cfg(feature = "startup_mode")]
    {
        const MODE: u8 = match u8::from_str_radix(env!("STARTUP_MODE"), 10) {
            Ok(mode) => mode,
            Err(_) => panic!("STARTUP_MODE must be set to a mode number, 0-255"),
        };
        match VideoMode::by_number(MODE, false) {
            Some(mode) => return vdp.boot_in_mode(mode),
            None => debug_log!(vdp, "STARTUP_MODE {MODE}: no such mode\r\n"),
        }
    }

    vdp.boot();
}

/// Report heap regions and check where allocations land.
fn memory_report(vdp: &mut RustyVdp<AgonHAL>) {
    for region in [MemRegion::Internal, MemRegion::Dma, MemRegion::Psram] {
        debug_log!(
            vdp,
            "heap {:?}: {} bytes free, largest block {}\r\n",
            region,
            region.free_bytes(),
            region.largest_free_block()
        );
    }

    // Large ordinary allocations go to PSRAM by default.
    let mut big = vec![0u8; 256 * 1024];
    *big.last_mut().unwrap() = 0xa5;
    let small = Box::new([0u8; 64]);

    // DMA buffers must be in internal DRAM.
    let mut dma = CapsBuffer::<u32>::dma(1024).expect("DMA buffer allocation failed");
    dma[1023] = 0xdead_beef;

    for (name, ptr, expect) in [
        ("Vec 256KiB", big.as_ptr(), MemRegion::Psram),
        ("Box 64B", small.as_ptr(), MemRegion::Dma),
        (
            "CapsBuffer::dma 4KiB",
            dma.as_ptr().cast::<u8>(),
            MemRegion::Dma,
        ),
    ] {
        let region = MemRegion::of(ptr);
        debug_log!(
            vdp,
            "{} at {:p}: {:?} [{}]\r\n",
            name,
            ptr,
            region,
            if region == Some(expect) {
                "OK"
            } else {
                "UNEXPECTED"
            }
        );
    }
}

/// Run vdpbench's tests on the VDP and print the results on DBGSerial
/// (`make bench-probe`). On a thread of its own: the main task's stack is
/// too small for some of the tests.
#[cfg(feature = "bench-probe")]
fn bench_probe(vdp: &mut RustyVdp<AgonHAL>) {
    struct Vdp(*mut RustyVdp<AgonHAL>);
    // SAFETY: the main task waits on the thread, leaving the VDP alone.
    unsafe impl Send for Vdp {}

    let p = Vdp(vdp);
    let table = std::thread::Builder::new()
        .stack_size(32 * 1024)
        .spawn(move || {
            let p = p;
            // SAFETY: as above; nothing else has the VDP until this returns.
            let vdp = unsafe { &mut *p.0 };
            let r = vdp.bench(&[11, 10, 9, 8], std::time::Duration::from_millis(if option_env!("PROBE_QUICK").is_some() { 5 } else { 500 }));
            let mut t = r.table();
            for m in [11u8, 8] {
                vdp.write_vdu(&[22, m, 23, 0, 0xC0, 0]);
                t += &format!("layers, mode {m}:\n{}", vdp.bench_layers());
            }
            for m in [6u8, 4, 8] {
                t += &format!("terminal, mode {m}, per byte:\n{}", vdp.bench_terminal(m));
            }
            t
        })
        .expect("bench thread")
        .join()
        .expect("bench thread panicked");

    debug_log!(
        vdp,
        "BENCH-BEGIN\r\n{}BENCH-END\r\n",
        table.replace('\n', "\r\n")
    );
}
