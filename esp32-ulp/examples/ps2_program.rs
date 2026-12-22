//! Print the PS/2 ULP program for the Agon's pins (keyboard clock GPIO33,
//! data GPIO32; mouse clock GPIO26, data GPIO27), for
//! scripts/ulp_ps2_harness.c: a line with each port's mailbox word
//! addresses and then the ring length, then one hex word per line.

use esp32_ulp::ps2;

fn main() {
    let program = ps2::program([(33, 32), (26, 27)]).expect("RTC GPIOs");

    for port in 0..ps2::PORTS {
        let m = ps2::mailbox(port);
        print!(
            "{} {} {} {} {} {} {} ",
            m.tx_req, m.tx_frame, m.tx_status, m.rx_head, m.rx_tail, m.rx_overrun, m.rx_ring
        );
    }
    println!("{}", ps2::RX_RING_LEN);

    for w in program {
        println!("{w:08x}");
    }
}
