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

All 360 measured captures used GDI. Each display exceeded 100 ms once per
run. Instrument DXGI attempts and fallback timing before attributing those
stalls to a specific cause. All 180 measured codec frames decoded. Each
run measured 47.82 dB luma PSNR and zero missed bright pixels out of
5,633,280. This pattern starts at 720p and does not measure detail lost
during desktop resizing. No live client sessions were included.
