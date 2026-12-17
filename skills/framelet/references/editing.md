# Efficient GIF review / 高效剪辑

Inspect duration and available timeline first. Query actions, then use `framelet_analyze` for unknown/multiple changes. This combines spatial differences with recorded input; it does not recognize semantic importance and cannot reconstruct unrecorded history.

Encoded frame numbers are not seconds or guaranteed capture-sample numbers. Probe requested playback times to inspect timed states; one image per second can miss subsecond changes. For frame-level investigation use actual sample times and gaps in the timeline, then inspect relevant encoded frame intervals. Set `merge_identical:false` on recording and on editing to keep identical encoded frames separate; GIF timing, color quantization, missed samples and edits still limit exact correspondence.

Probe several requested timestamps together. Reuse each returned half-open frame interval to avoid decoding or visually inspecting the same frame again. Use numeric reference/region comparisons for intermediate boundary checks; export a sheet only when images will answer a visual question.

Binary search is useful only inside a known monotonic boundary with a fixed reference and stable comparison region. Split A→B→A, reverse scrolling and multiple actions into intervals before local refinement. Animations can disturb the predicate; review ambiguous boundary images rather than trusting a scalar threshold alone.

Keep head/tail context around the chosen action, then edit to a new path. Inspect the derived duration and batch-probe the opening, action and closing positions. Derived asset/frame identity changes; original event/sample identity and computer time remain the references for traceable edits.

For multiple reviewed moments, pass ordered non-overlapping ranges to framelet_edit; crop and masks use source GIF pixels. Redaction removes keyboard events and masked coordinates from the derived timeline; original files remain sensitive. Crop of a scaled source with a timeline is explicitly refused.

Optionally set `highlight_clicks` to draw rings for recorded system clicks (requires the timeline), or `max_bytes` for a strict output limit. The limit never silently reduces quality: if it fails, choose shorter ranges or a smaller crop and retry with a new output path. `window_handle` selects a fixed desktop rectangle at capture start; it does not follow movement or bypass occlusion.

Use `find_text` on `framelet_probe_frames` for literal local Windows OCR matching at up to 16 timestamps. A negative match covers only those frames and can reflect OCR errors. When reduced color fidelity is acceptable, enable `auto_compress` with `max_bytes`; check the reported color precision and review readability before delivering.

Human-facing GIFs: analyze returns quality (long holds, original action-window sampling and native intent markers). Use prepare_demo for a separate candidate or edit a reviewed explicit range. It keeps internal waits and never marks a candidate visually approved. Marker begin/end are intent, not proof of UI response; incomplete markers block automatic trimming. Preserve transient single frames. Prefer one analysis plus a batch of action-aware probes (and omit `output` with `include_image:true` for ephemeral previews) to uniform samples or frame-by-frame model calls. Keep final deliverables small (`ranges`, `crop`, `max_bytes`, `auto_compress:true`), and clean up bulky raw captures, extracted frame folders, and temporary PNGs with `framelet_cleanup` after final visual approval. On failure retain published media and inspect pending/manifest state; choose a new output rather than overwriting a partial delivery.
