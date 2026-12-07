/* Runs rusty-vdp's PS/2 ULP program (esp32-ulp, printed by its
 * ps2_program example, on stdin) on flexe-agon-emulator's ULP interpreter
 * against its PS/2 keyboard and mouse models (adapter/ulp.c, adapter/ps2.c;
 * MIT), with this harness playing the main CPU's side of the mailboxes.
 *
 * Built and run by `make ulp-test`. Exits non-zero on failure.
 */
#include "ulp.h"
#include "ps2.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

volatile int emu_app_running = 1;

static xtensa_mem_t *m;
static esp32_periph_t *p;
static agon_ulp_t u;
static agon_ps2_t k, mouse;
/* Port 0 (keyboard) mailbox; the mouse's is in mb[1]. The keyboard tests
 * use port 0 through these names. */
static struct { unsigned tx_req, tx_frame, tx_status, rx_head, rx_tail, rx_overrun, rx_ring, ring_tail; } mb[2];
static unsigned RX_LEN;
#define TX_REQ mb[0].tx_req
#define TX_FRAME mb[0].tx_frame
#define TX_STATUS mb[0].tx_status
#define RX_HEAD mb[0].rx_head
#define RX_TAIL mb[0].rx_tail
#define RX_OVERRUN mb[0].rx_overrun
#define RX_RING mb[0].rx_ring
#define tail mb[0].ring_tail
/* The "CPU" stops reading the ring while set. */
static int cpu_stalled;
/* Simulate a keyboard slow to start clocking after a request to send:
 * the model is not ticked for this long once the host releases CLK. */
static uint64_t slow_start_us, frozen_at;
static int failures;
/* Bytes the "CPU" has taken from the ring, as the HAL polls it. */
static uint8_t rxbuf[4096], mrxbuf[4096];
static int rxlen, mrxlen;
static void poll_ring(void);
static void poll_mouse_ring(void);

#define SLOW(w) (0x50000000u + 4u * (w))
static unsigned rd(unsigned w) { return mem_read32(m, SLOW(w)) & 0xffff; }
static void wr(unsigned w, unsigned v) { mem_write32(m, SLOW(w), v); }
static uint64_t now_us(void) { return u.ticks / 8; }

/* Run the ULP and keyboard for `us` microseconds. */
static void run(uint64_t us) {
    uint64_t end = u.ticks + us * 8, poll = u.ticks;
    while (u.ticks < end) {
        if (u.ticks >= poll) { if (!cpu_stalled) { poll_ring(); poll_mouse_ring(); } poll = u.ticks + 8000; } /* every 1ms */
        /* RTC_GPIO_ENABLE: bit 22 is CLK (RTC GPIO 8) driven low. */
        int clk_released = !(mem_read32(m, 0x3ff4840c) & (1u << 22));
        if (slow_start_us && k.inhibit && clk_released && !frozen_at) frozen_at = now_us() ? now_us() : 1;
        if (frozen_at && now_us() - frozen_at >= slow_start_us) { slow_start_us = 0; frozen_at = 0; }
        if (!frozen_at) agon_ps2_tick(&k, p, now_us());
        else agon_ps2_lines(&k, p, now_us());
        agon_ps2_tick(&mouse, p, now_us());
        unsigned t = agon_ulp_step(&u, m, p);
        if (!t || k.fault || mouse.fault) { fprintf(stderr, "FAIL: ULP/PS2 fault at pc %u\n", u.pc); exit(1); }
        u.ticks += t;
    }
}

static int parity_ok(unsigned frame) {
    unsigned ones = 0;
    for (int i = 1; i <= 9; i++) ones += (frame >> i) & 1;
    return ones & 1;
}

/* Take received frames from the ring, validated as the CPU does. */
static void poll_ring(void) {
    while (tail != rd(RX_HEAD)) {
        unsigned f = rd(RX_RING + tail);
        tail = (tail + 1) % RX_LEN;
        if ((f & 1) || !(f & 0x400) || !parity_ok(f)) {
            printf("bad frame %03x\n", f); failures++; continue;
        }
        if (rxlen < (int)sizeof rxbuf) rxbuf[rxlen++] = (f >> 1) & 0xff;
    }
    wr(RX_TAIL, tail);
}

/* The same for the mouse port. */
static void poll_mouse_ring(void) {
    while (mb[1].ring_tail != rd(mb[1].rx_head)) {
        unsigned f = rd(mb[1].rx_ring + mb[1].ring_tail);
        mb[1].ring_tail = (mb[1].ring_tail + 1) % RX_LEN;
        if ((f & 1) || !(f & 0x400) || !parity_ok(f)) {
            printf("bad mouse frame %03x\n", f); failures++; continue;
        }
        if (mrxlen < (int)sizeof mrxbuf) mrxbuf[mrxlen++] = (f >> 1) & 0xff;
    }
    wr(mb[1].rx_tail, mb[1].ring_tail);
}

static int mouse_receive(uint8_t *out, int max) {
    poll_mouse_ring();
    int n = mrxlen < max ? mrxlen : max;
    memcpy(out, mrxbuf, n);
    mrxlen = 0;
    return n;
}

static void mouse_expect(const char *what, const uint8_t *want, int nwant) {
    uint8_t got[64]; int n = mouse_receive(got, 64);
    int ok = n == nwant && !memcmp(got, want, n);
    printf("%s mouse %s:", ok ? "ok  " : "FAIL", what);
    for (int i = 0; i < n; i++) printf(" %02x", got[i]);
    printf("\n");
    if (!ok) failures++;
}

/* Send a byte to the mouse; fails the test unless the ULP sent it. */
static void mouse_send(uint8_t b) {
    unsigned ones = 0;
    for (int i = 0; i < 8; i++) ones += (b >> i) & 1;
    wr(mb[1].tx_frame, b | ((ones & 1) ? 0 : 0x100) | 0x200);
    wr(mb[1].tx_status, 0);
    wr(mb[1].tx_req, 1);
    for (int i = 0; i < 200 && rd(mb[1].tx_req); i++) run(500);
    unsigned status = rd(mb[1].tx_req) ? 0 : rd(mb[1].tx_status);
    if (status != 1) { printf("FAIL mouse send %02x: status %u\n", b, status); failures++; }
    run(5000);
}

/* Received bytes since the last call. */
static int receive(uint8_t *out, int max) {
    poll_ring();
    int n = rxlen < max ? rxlen : max;
    memcpy(out, rxbuf, n);
    rxlen = 0;
    return n;
}

static void expect(const char *what, const uint8_t *want, int nwant) {
    uint8_t got[64]; int n = receive(got, 64);
    int ok = n == nwant && !memcmp(got, want, n);
    printf("%s %s:", ok ? "ok  " : "FAIL", what);
    for (int i = 0; i < n; i++) printf(" %02x", got[i]);
    printf("\n");
    if (!ok) failures++;
}

/* Send a byte; returns the ULP's TX_STATUS (1 ok, 2 failed), 0 if stuck. */
static unsigned send_status(uint8_t b) {
    unsigned ones = 0;
    for (int i = 0; i < 8; i++) ones += (b >> i) & 1;
    wr(TX_FRAME, b | ((ones & 1) ? 0 : 0x100) | 0x200);
    wr(TX_STATUS, 0);
    wr(TX_REQ, 1);
    for (int i = 0; i < 200 && rd(TX_REQ); i++) run(500);
    unsigned status = rd(TX_REQ) ? 0 : rd(TX_STATUS);
    run(5000); /* the keyboard's reply */
    return status;
}

static void send(uint8_t b) {
    unsigned status = send_status(b);
    if (status != 1) { printf("FAIL send %02x: status %u\n", b, status); failures++; }
}

int main(void) {
    m = mem_create(); p = periph_create(m);
    for (int port = 0; port < 2; port++)
        if (scanf("%u %u %u %u %u %u %u", &mb[port].tx_req, &mb[port].tx_frame, &mb[port].tx_status,
                  &mb[port].rx_head, &mb[port].rx_tail, &mb[port].rx_overrun, &mb[port].rx_ring) != 7) return 2;
    if (scanf("%u", &RX_LEN) != 1) return 2;
    unsigned w, n = 0;
    while (scanf("%x", &w) == 1) mem_write32(m, SLOW(n++), w);
    printf("program: %u words\n", n);
    agon_ps2_init(&k, p);
    agon_ps2_mouse_init(&mouse, p);
    mem_write32(m, 0x3ff4882c, 0x300); /* force start at word 0 */
    run(1000);
    run(5000);
    mouse_expect("power on -> BAT ok, ID", (uint8_t[]){0xaa, 0x00}, 2);

    send(0xff);
    expect("reset -> ack, BAT ok", (uint8_t[]){0xfa, 0xaa}, 2);
    send(0xed); send(0x04);
    expect("set LEDs -> acks", (uint8_t[]){0xfa, 0xfa}, 2);
    if (k.leds != 4) { printf("FAIL leds %u\n", k.leds); failures++; } else printf("ok   keyboard LEDs = caps\n");
    send(0xf3); send(0x2c);
    expect("typematic -> acks", (uint8_t[]){0xfa, 0xfa}, 2);
    if (k.delay_us != 500000 || k.period_us != 100000) {
        printf("FAIL typematic %llu/%llu\n", (unsigned long long)k.delay_us, (unsigned long long)k.period_us); failures++;
    } else printf("ok   typematic 500ms / 100ms\n");

    agon_ps2_event(&k, 0x1c, 1, now_us()); run(3000);
    agon_ps2_event(&k, 0x1c, 0, now_us()); run(5000);
    expect("A down, up", (uint8_t[]){0x1c, 0xf0, 0x1c}, 3);
    agon_ps2_event(&k, 0xe06b, 1, now_us()); run(3000);
    agon_ps2_event(&k, 0xe06b, 0, now_us()); run(5000);
    expect("Left down, up", (uint8_t[]){0xe0, 0x6b, 0xe0, 0xf0, 0x6b}, 5);

    /* Held for 750ms: first repeat at 500ms, then every 100ms. */
    agon_ps2_event(&k, 0x29, 1, now_us()); run(750000);
    agon_ps2_event(&k, 0x29, 0, now_us()); run(5000);
    expect("Space held 750ms", (uint8_t[]){0x29, 0x29, 0x29, 0x29, 0xf0, 0x29}, 6);

    /* A command while keys stream in: 30 bytes queued in the keyboard. */
    for (int i = 0; i < 10; i++) { agon_ps2_event(&k, 0x1c, 1, now_us()); agon_ps2_event(&k, 0x1c, 0, now_us()); }
    send(0xed); send(0x00);
    run(60000); /* about 1ms per byte still queued */
    uint8_t got[64]; int got_n = receive(got, 64), keys = 0, acks = 0;
    for (int i = 0; i < got_n; i++) { keys += got[i] == 0x1c; acks += got[i] == 0xfa; }
    if (getenv("HARNESS_TRACE")) { for (int i = 0; i < got_n; i++) printf(" %02x", got[i]); printf("\n"); }
    if (keys == 20 && acks == 2 && k.leds == 0) printf("ok   command amid typing: 20 key bytes, 2 acks\n");
    else { printf("FAIL command amid typing: %d key bytes, %d acks, leds %u\n", keys, acks, k.leds); failures++; }

    /* A keyboard taking 14ms to start clocking (PS/2 allows 15ms). */
    slow_start_us = 14000;
    send(0xed); send(0x02);
    expect("set LEDs, keyboard slow to start -> acks", (uint8_t[]){0xfa, 0xfa}, 2);
    /* Start delays at many phases against the ULP's polling: the first
     * clock edge must not be missed (else every bit goes a clock late). */
    int phase_fails = 0;
    for (int i = 0; i < 24; i++) {
        slow_start_us = 300 + i * 7;
        if (send_status(0xee) != 1) phase_fails++;
        uint8_t r[8]; int n = receive(r, 8);
        if (n != 1 || r[0] != 0xee) phase_fails++;
    }
    if (!phase_fails) printf("ok   echo with 24 keyboard start delays\n");
    else { printf("FAIL echo with 24 keyboard start delays: %d failed\n", phase_fails); failures++; }

    /* One that never starts: the ULP gives up, reports it, and recovers. */
    slow_start_us = 40000;
    unsigned st = send_status(0xed);
    run(50000);
    receive(got, 64);
    if (st == 2) printf("ok   keyboard silent for 40ms: send reported failed\n");
    else { printf("FAIL keyboard silent for 40ms: status %u\n", st); failures++; }
    send(0xed); send(0x00);
    expect("then set LEDs -> acks", (uint8_t[]){0xfa, 0xfa}, 2);

    /* CPU stops reading: the ring fills, later frames are dropped and
     * counted, and the frames kept are intact. */
    cpu_stalled = 1;
    unsigned before = rd(RX_OVERRUN);
    for (int i = 0; i < 40; i++) { agon_ps2_event(&k, 0x1c, 1, now_us()); agon_ps2_event(&k, 0x1c, 0, now_us()); }
    run(200000);
    cpu_stalled = 0;
    got_n = receive(got, 64);
    unsigned dropped = rd(RX_OVERRUN) - before;
    int intact = got_n == (int)RX_LEN - 1;
    for (int i = 0; intact && i < got_n; i++) intact = got[i] == (i % 3 == 1 ? 0xf0 : 0x1c);
    if (intact && dropped == 120 - (RX_LEN - 1)) printf("ok   ring full: kept %d frames, counted %u dropped\n", got_n, dropped);
    else { printf("FAIL ring full: kept %d frames (intact %d), %u dropped\n", got_n, intact, dropped); failures++; }
    agon_ps2_event(&k, 0x29, 1, now_us()); run(5000);
    expect("then typing again", (uint8_t[]){0x29}, 1);

    /* The mouse port: reset, IntelliMouse knock, then streaming. */
    mouse_send(0xff);
    mouse_expect("reset -> ack, BAT ok, ID", (uint8_t[]){0xfa, 0xaa, 0x00}, 3);
    mouse_send(0xf3); mouse_send(200); mouse_send(0xf3); mouse_send(100); mouse_send(0xf3); mouse_send(80);
    mouse_send(0xf2);
    mouse_expect("IntelliMouse knock, identify -> ID 3", (uint8_t[]){0xfa, 0xfa, 0xfa, 0xfa, 0xfa, 0xfa, 0xfa, 0x03}, 8);
    mouse_send(0xf4);
    mouse_expect("enable reporting", (uint8_t[]){0xfa}, 1);
    agon_ps2_mouse_event(&mouse, 5, -3, 1, 1); run(10000);
    mouse_expect("move with left button", (uint8_t[]){0x29, 0x05, 0xfd, 0x01}, 4);

    /* Both ports at once: the ULP inhibits one while it takes a frame
     * from the other, and neither loses or garbles a byte. */
    for (int i = 0; i < 10; i++) {
        agon_ps2_event(&k, 0x1c, 1, now_us()); agon_ps2_event(&k, 0x1c, 0, now_us());
        agon_ps2_mouse_event(&mouse, i, -i, 0, 0);
    }
    run(200000);
    got_n = receive(got, 64);
    uint8_t mgot[64]; int mgot_n = mouse_receive(mgot, 64), mouse_ok = mgot_n == 40;
    for (int i = 0; mouse_ok && i < 10; i++)
        mouse_ok = mgot[i * 4] == (i ? 0x28 : 0x08) && mgot[i * 4 + 1] == i && mgot[i * 4 + 2] == (uint8_t)-i && !mgot[i * 4 + 3];
    int keys_ok = got_n == 30;
    for (int i = 0; keys_ok && i < got_n; i++) keys_ok = got[i] == (i % 3 == 1 ? 0xf0 : 0x1c);
    if (mouse_ok && keys_ok) printf("ok   keyboard and mouse together: 30 key bytes, 10 mouse packets\n");
    else { printf("FAIL keyboard and mouse together: %d key bytes (ok %d), %d mouse bytes (ok %d)\n", got_n, keys_ok, mgot_n, mouse_ok); failures++; }

    /* A command to the keyboard while the mouse streams. */
    for (int i = 0; i < 5; i++) agon_ps2_mouse_event(&mouse, 1, 1, 0, 0);
    send(0xed); send(0x04);
    run(50000);
    expect("set LEDs while the mouse moves -> acks", (uint8_t[]){0xfa, 0xfa}, 2);
    mgot_n = mouse_receive(mgot, 64);
    if (mgot_n % 4 == 0 && mgot_n > 0) printf("ok   mouse packets meanwhile: %d bytes\n", mgot_n);
    else { printf("FAIL mouse packets meanwhile: %d bytes\n", mgot_n); failures++; }

    printf(failures ? "FAIL: %d\n" : "PASS: ULP PS/2 program\n", failures);
    return failures != 0;
}
