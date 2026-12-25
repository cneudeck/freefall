# Windows desktop benchmark

## Offline measurements

Use the Windows build prerequisites in the README. Run on an interactive
desktop with no sensitive windows open. Frames stay in memory. These ignored
tests never connect to Skydive or record audio.

```powershell
$env:CMAKE_POLICY_VERSION_MINIMUM = "3.5"
cargo test --release --locked --lib --bin freefall-rtc phase2_ -- --ignored --nocapture --test-threads=1
```

Each test discards five warm-up samples and collects 60 samples. Percentiles
use nearest ranks. Compare several runs with the same display settings, power
mode and desktop activity. Keep the capture backend counts with the results.

- Capture measures one monitor at a time at a target 10 Hz. It times native
  acquisition, scaling and RGB frame preparation. Cached frames may occur on
  a static desktop. The test does not measure unique frames per second.
  Keep something animating on each display and check the changed count.
- Codec measures the production RGB packet encoder on synthetic 1280x720
  scrolling strokes. It excludes packet construction and decoding. Luma PSNR
  uses a 255 peak and limited-range reference. Missed strokes count bright
  pixels decoded below luma 128. Both scores exclude dropped frames, so
  check the decoded count. These metrics do not measure OCR or text recognition.
- These separate stage timings exclude network, inference, audio and input
  execution. Do not sum the percentiles or treat them as response latency.

## Paired desktop trial for a future live comparison

The self-contained desktop-trial.html file runs offline. Connecting either
client shares screen content and consumes allowance. Use a clean test display
and close private apps before connecting. Run only one client at a time.

1. Record the app versions, speed settings, display, scaling, browser zoom
   and network. Use the same display and 100% browser zoom for both clients.
2. Open the file locally. Select the client and trial number. Use the same
   typed prompt each time, with a fresh task context.
   > Follow the page instruction once. Click the matching tile, type the reference exactly into Answer, then click Submit. Stop there.
3. Run trials 1 through 10 for each client. Alternate which client goes first
   on each pair. At 30 seconds mark unfinished tasks as timeouts and count
   them as failures. Record them separately if Submit was never reached.
4. Record prompt submission to first click separately with a stopwatch.
   The page times only first tile click to submission. Rows stay in memory
   until reload. Copy the results before closing the page.
5. Compare first-click hits, exact strings, joint successes and timeouts out
   of ten. Compare median times for pairs where both succeeded. Repeat on
   the second display separately. Ten trials are exploratory.

## Initial release baseline

Three consecutive runs on one Windows desktop. Each cell gives p50 / p95 in ms.

| Stage | Run 1 | Run 2 | Run 3 |
| --- | --- | --- | --- |
| 2560x1440 to 1280x720 | 20.30 / 22.25 | 20.25 / 22.01 | 20.20 / 21.65 |
| 1920x1080 to 1280x720 | 14.70 / 15.23 | 14.69 / 15.63 | 14.70 / 15.71 |
| RGB to H.264 | 12.04 / 17.55 | 11.97 / 17.63 | 12.23 / 17.57 |

These runs match a sleeping display, not normal use (see Phase 3).
All 360 measured captures used GDI. Each display exceeded 100 ms once per
run. Instrument DXGI attempts and fallback timing before attributing those
stalls to a specific cause. All 180 measured codec frames decoded. Each
run measured 47.82 dB luma PSNR and zero missed bright pixels out of
5,633,280. This pattern starts at 720p and does not measure detail lost
during desktop resizing. No live client sessions were included.

## Phase 3 results

DXGI delivers no frames while a display sleeps. The old client fell back to GDI
and blocked for about 320 ms every 5 seconds retrying. It now waits once, then
polls, and it restarts the display idle timer on each capture.

One run per row, each display switched off 5 seconds before the run. Cells give
p50 / maximum in ms for 2560x1440 and 1920x1080 scaled to 720 lines. The old
build did not report a maximum.

| Build | Backend | 2560x1440 | 1920x1080 | Over 100 ms |
| --- | --- | --- | --- | --- |
| Before | GDI | 19.92 / - | 14.13 / - | 1 per display |
| Polling retry only | GDI | 19.97 / 21.90 | 14.26 / 17.86 | 0 |
| Polling and idle timer | DXGI | 3.07 / 5.43 | 3.12 / 4.42 | 0 |

With the displays on and a small window flashing, DXGI measured 4.41 / 5.16 and
4.09 / 4.70 at 720 lines. At least 10 of 60 samples per display had new content.

`FREEFALL_CAPTURE_HEIGHT=1080` is opt-in:

| Measure | 720 lines | 1080 lines |
| --- | --- | --- |
| Capture 2560x1440, p50 | 4.41 ms | 7.96 ms |
| Capture 1920x1080, p50 | 4.09 ms | 2.43 ms |
| H.264 encode, p50 / p95 | 12.14 / 17.61 ms | 33.31 / 48.30 ms |
| Luma PSNR | 47.82 dB | 43.47 dB |

Windows OCR on 300 random six-character Consolas words, drawn at 2560x1440 and
scaled the same way without video compression, read this many exactly:

| Text height | 720 lines | 1080 lines |
| --- | --- | --- |
| 12 px | 0 | 23 |
| 14 px | 0 | 81 |
| 16 px | 2 | 164 |
| 20 px | 44 | 189 |

OCR is a proxy. Whether Skydive accepts or benefits from 1080 lines needs a live
session: the offer advertises H.264 level 3.1, which is limited to 1280x720.
