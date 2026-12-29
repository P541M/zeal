# Zeal desktop motion reference

Open [zeal-motion.html](zeal-motion.html) from a local checkout in a browser. The file contains the complete CSS, JavaScript and SVG paths. It runs offline. The toolbar, sample conversation and connection choices are demonstration UI. The loop selector is shared across scenes, so select the scene and loop shown below. Weave is an archived experiment.

| Desktop state | Prototype controls | Actual-size preview |
| --- | --- | --- |
| Active thinking in main or side chat | Thinking → Relay | ![Relay](relay.gif) |
| Loading or reconnecting | Loading → Breathe | ![Breathe](breath.gif) |
| First-run setup | Replay launch | [Watch the monochrome v2 entrance](zeal-launch-v2.mp4) |

Use the HTML as the timing and geometry reference. The GIFs sample one steady cycle at 20 fps. The video captures the original 1280 × 800 launch at 30 fps. Implement the motion in Rust with GPUI. Keep the reference files out of the application runtime.

## Geometry and loops

The source [light mark from PR 161](https://github.com/P541M/zeal/blob/0159dcaef5e01cede3dbd49ce442a8a3808defa7/assets/brand/zeal-mark-light.svg) has three subpaths in a 256 × 256 view box. The prototype reorders them from center, left, right into **left, center, right**. Use the theme foreground. Reserve a fixed box and keep the mark centered.

- **Relay** uses a 21 px box. Animate only the three path opacities. Start at 0, 240 and 480 ms respectively. Each repeats every 1500 ms. Opacity is 0.44 at 0%, 1 at 30%, then 0.44 at 68% and 100%. The initial delay runs once. Keep the label and timer still.
- **Breathe** uses a 74 px box in the loading scene. Move the whole mark together over 2500 ms. At 0% and 100% use scale 0.92 and opacity 0.58. At 48% use scale 1 and opacity 1. No stagger or rotation. The prototype calls this keyframe `breath`.

Both loops use CSS ease-in-out, cubic Bézier (0.42, 0, 0.58, 1), between keyframes. Stop redrawing on completion, cancellation or when hidden. Reduced motion uses the static mark and actual status text.

## First launch v2

Follow `launch()` in the HTML. Times below are absolute milliseconds from entry. The canvas starts blank. Use a monochrome mark without glow or color sweep.

| Start | Duration | Action |
| ---: | ---: | --- |
| 230 | 540 | Fade in and zoom the centered mark from 0.75 through 1.035 at offset 0.65 to 1. Use curve (0.2, 0.78, 0.26, 1). |
| 230, 340, 450 | 620 each | Assemble left, center and right around (128, 128). Start at offsets (−48, 12), (0, −32), (48, 12) in SVG units with rotations −12°, 12°, 12°. Fade each from zero to full opacity as it settles. |
| 1090 | 560 | Shrink and translate the same mark from the window center to its final 62 px box above the welcome title. Use curve (0.68, 0, 0.17, 1). |
| 1650, 1745, 1840, 1935, 2030 | 485 each | Fade in the heading, introduction, agent option, API key option and settings hint in order. Each rises 10 px. |

The large box is the minimum of 47% of window width, 32% of window height and 260 px. The default curve is (0.2, 0.75, 0.22, 1). Compute the destination from the final layout. The entrance ends at 2515 ms. Escape, resize or reduced motion should settle immediately. Do not replay this on routine loading or delay returning users.

## Native comparison

Check the inline mark at its actual size, a complete loading loop and the first-run sequence in both themes. Compare the launch at 0, 770, 1090, 1650 and 2515 ms. Verify that the UI stays responsive, status text remains accessible and failures replace waiting states. See [the UI style guide](../../../docs/UI_STYLE.md) for the rendered review checklist.
