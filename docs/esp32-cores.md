# ESP32 cores: tasks and interrupts, agon-vdp and rusty-vdp

Which tasks and interrupts each firmware has, and which core each runs on.
rusty-vdp's split is set by `specification.md` ("ESP32 cores"):

- Core 0: the UART interrupts, the VDU stream processor and application-layer
  threads (such as a terminal mode).
- Core 1: only video and audio: the video interrupt, the audio interrupt and
  the audio task.

The agon-vdp side was found by reading agon-vdp 2.16's sources, the vdp-gl
(FabGL) library it builds with, and its Arduino-ESP32 framework (PlatformIO
`framework-arduinoespressif32` 3.20014, ESP-IDF 4.4).

FabGL puts video on its "busy" core, `FABGLIB_VIDEO_CPUINTENSIVE_TASKS_CORE`
(`WIFI_TASK_CORE_ID ^ 1`, which is core 1 because Arduino pins WiFi to
core 0). Its "quiet" core, `CoreUsage::quietCore()`, is core 0. Neither
firmware uses WiFi.

The overall split is the same in both: video on core 1, VDU processing on
core 0. The differences are in where audio, the UART interrupts and keyboard
input are handled.

## Interrupts

| Interrupt | agon-vdp | rusty-vdp |
|---|---|---|
| **Video (I2S1)**, renders lines | **Core 1**, level 1, `ESP_INTR_FLAG_IRAM` (`vgapalettedcontroller.cpp`). It also wakes the drawing task at vsync. | **Core 1**, level 3, code in IRAM (`agon-hal/src/video.rs`). It only renders lines. |
| **Audio (I2S0)** | **Core 0**, level 1 (`soundgen.cpp`). It mixes and fills each sample buffer inside the interrupt. | **Core 1**, level 1, code in IRAM (`agon-hal/src/audio.rs`). It only wakes the audio task. |
| **UART0 (DBGSerial)** and **UART2 (VDPSerial)** | **Core 1**, level 1. They're installed by `setup()`, which runs in Arduino's `loopTask` on core 1. | **Core 0**, level 1. They're installed by the main task on core 0 (`AgonHAL::new`). |
| **PS/2 (ULP wake)** | **Core 1**, level 2 (`ps2controller.cpp`). FabGL forces core 1, saying some boards only take RTC interrupts there. | None: the VDU loop polls the ULP's mailbox. |
| **esp_timer** | Core 0 | Core 0 |

The ESP-IDF UART driver allocates its interrupt on the core that calls
`uart_driver_install`, and `esp_intr_alloc` uses the calling core. Both
firmwares allocate the video interrupt on core 1 through an IPC call: FabGL's
`esp_intr_alloc_pinnedToCore`, and rusty-vdp's `alloc_isr`.

## Tasks

| Task | agon-vdp | rusty-vdp |
|---|---|---|
| **VDU processing** | `processLoop`: core 0, priority 3 (`video.ino`) | Main task: core 0, priority 1 |
| **Drawing** | `primitiveExecTask`: core 0, priority 5 (`vgabasecontroller.cpp`). It runs the drawing commands `processLoop` queues and is woken at each vsync. | No separate task: the VDU loop draws straight into the framebuffer. |
| **Audio** | `audioDriver`: core 0, priority 3 (`agon_audio.h`). It updates envelopes and channels every 1 ms; the samples are mixed in the interrupt. | `audio`: core 1, priority 15. It generates samples when the interrupt wakes it. |
| **Keyboard** (scancodes to keys) | FabGL task, **not pinned to a core**, priority 5 (`keyboard.cpp`) | None: decoded in the VDU loop |
| **Mouse** | FabGL task, **not pinned**, priority 5 (`mouse.cpp`) | `ps2mouse`: core 0, priority 2. It sets the mouse up, then hands its reports to the VDU loop. |
| **Terminal mode** (CP/M) | Two FabGL tasks, **not pinned**, priority 5, plus a cursor-blink FreeRTOS timer (`terminal.cpp`) | None: the VDU loop feeds it bytes and keys and runs its blink timer, on core 0 |
| Arduino `loopTask` | Core 1, priority 1. It only runs `setup()`, then sleeps in `delay(1000)` forever. | Doesn't exist |
| System tasks (esp_timer, FreeRTOS timers) | ESP-IDF 4.4 defaults | Core 0, set in `agon-hal/sdkconfig.defaults` |
| IPC, idle, tick | Both cores | Both cores |

Arduino's `HardwareSerial` creates a `uart_event_task` only when a receive
callback is set; agon-vdp sets none, so it has no such task.

rusty-vdp also makes core 0 the default for any other thread:
`CONFIG_PTHREAD_DEFAULT_CORE_0`, and `Audio::start` restores a core-0
`ThreadSpawnConfiguration` after spawning the audio task.

## What differs, and what it means

1. **Audio moved to core 1.** In agon-vdp, sound shares core 0 with VDU
   processing and drawing, and every sample is mixed inside an interrupt.
   rusty-vdp moves it to the video core, and the interrupt only wakes a task.
   The video interrupt is at a higher level, so it can delay audio but never
   the other way round; the 4-buffer DMA ring gives about 23 ms of slack to
   absorb that.
2. **The UART interrupts are on the other core in agon-vdp.** They end up on
   core 1 there, apparently by accident: Arduino runs `setup()` on core 1. So
   in agon-vdp, serial reception competes with video, and VDPSerial runs at
   1,152,000 baud. The specification puts them on core 0, next to the VDU loop
   that reads them, and rusty-vdp does that.
3. **Video interrupt priority is reversed.** FabGL puts video at level 1 so
   that the PS/2 interrupt (level 2) can preempt it, because both are on
   core 1. rusty-vdp has no PS/2 interrupt, so video can take level 3 and
   nothing else on core 1 can delay it.
4. **agon-vdp has unpinned tasks.** The keyboard, mouse and terminal tasks can
   run on either core, including the video core. In rusty-vdp nothing but
   video and audio can run on core 1, apart from the IPC and idle tasks and
   the tick, which every core needs.
5. **Drawing happens in the VDU loop.** agon-vdp hands drawing commands to a
   separate task woken at vsync; rusty-vdp draws immediately in the VDU loop
   on core 0. The results are the same on screen; rusty-vdp just has no queue
   in between.
6. **`ESP_INTR_FLAG_IRAM`.** agon-vdp sets it on the video interrupt, so the
   picture keeps going even while flash is being written. rusty-vdp's handlers
   are in IRAM but don't set the flag, so they would be held off during a
   flash write. That only matters if rusty-vdp ever writes flash, such as NVS
   settings, which it doesn't do today.
