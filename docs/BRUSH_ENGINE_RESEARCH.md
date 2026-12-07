# Stick brush-engine research and integration plan

Research snapshot: 6 December 2026.

## Decision

Use Hokusai 0.3.0 as Stick's native dynamic engine for MyPaint .myb presets. Keep Stick's current import adapters and raster-stamp fallback for other vendor formats. Do not replace the whole drawing renderer with ProCraft or a second GPU framework in this pass.

## Hokusai

Repository: https://github.com/reearth/hokusai
Crate: https://crates.io/crates/hokusai
License: MIT OR Apache-2.0
Minimum Rust version in the upstream workspace: 1.88.

Hokusai is a pure-Rust brush engine inspired by libmypaint. The umbrella crate provides the MyPaint JSON parser and a reference in-memory tiled surface. Its parser preserves unknown settings for round-tripping. Upstream documents close brush-pack compatibility, but not perfect parity: 188 of 196 tested presets match the current reference suite.

Stick uses the memory-tiled backend and its existing tiny-skia renderer. The adapter converts Hokusai's premultiplied linear-light tiles into Stick's existing premultiplied sRGB pixmap. This avoids pulling in Hokusai's separate tiny-skia backend and avoids a second tiny-skia version.

Current integration:
- MyPaint .myb files are parsed by Hokusai and rendered dynamically in both canvas preview and raster export.
- Pressure mappings, hardness, spacing, shape, scatter and supported libmypaint dynamics remain part of the preset rather than being reduced to one static stamp.
- Presets that require destination-aware operations (smudge, spectral paint, eraser, alpha lock or colorize) deliberately use the existing raster fallback for now; rendering each stroke onto an isolated transparent surface would otherwise produce incorrect results.
- Existing importers still create a raster preview tip, which is retained as a safe fallback if a preset cannot be parsed or exceeds the renderer's safety limits.
- Stick's current StrokePoint stores position and pressure only. Hokusai speed is therefore estimated from sampled point distance; stylus tilt and exact event timestamps are not yet persisted.
- Hokusai's upstream notes that its legacy stroke_to path does not yet provide full parity for the spectral pigment-mixing paint mode. Do not advertise all MyPaint wet-pigment presets as perfectly identical to MyPaint.

## ProCraft study

Repository: https://github.com/bearcraft-studios/procraft
License declared by the project: MIT OR Apache-2.0.

The most useful architectural separation is:
- engine: brush data model, settings, pressure curves, textures, shape/grain resources and brush-file parsing.
- GPU: tiled canvas rendering, stamp submission and specialized smudge processing.
- core: brush-library organization, presets and application-level orchestration.
- bundled plugins: optional engine-specific integrations, including a Krita-brush plugin.

ProCraft documents native read support for .brush, .brushset and .brushlibrary with settings preserved; it maps Photoshop ABR tips, textures and dynamics into its own brush model; and its Krita brush plugin is the route to Krita-native rendering. Its Brush Studio exposes Stroke Path, Stabilization, Taper, Shape, Grain, Rendering, Wet Mix and Color Dynamics. Stick now has an independent bounded NSKeyedArchiver adapter for Procreate packs, but it is not ProCraft's parser and does not reproduce all of ProCraft's mapped settings or rendering.

The brush-file model is particularly useful: it keeps shape, grain, metallic and roughness resources separate from settings; stores pressure curves for individual controls; and represents dual brushes explicitly. The library model groups brushes into named sets and preserves the selected paint, smudge and erase brushes. This is a better long-term direction than treating every imported brush as only a PNG tip plus a handful of scalar values.

What Stick should adopt from the study:
1. A versioned BrushPreset model with grouped settings for Stroke, Shape, Texture/Grain, Dynamics, Color, Wet Mix and Rendering.
2. Brush resources stored beside the preset with safe relative paths, hashes, thumbnails and import provenance.
3. Brush sets and packs with stable IDs, names, author metadata and deterministic import results.
4. A Brush Studio preview canvas so users can test pressure ramps, spacing, tilt, texture and wet blending before saving.
5. A renderer interface that lets Hokusai, Stick's raster-stamp engine and future GPU engines coexist without changing project-file semantics.
6. Tile-level caching and bounded smudge buffers before attempting a wholesale GPU rewrite.

What not to transplant now:
- Do not port ProCraft's complete engine and wgpu canvas wholesale. It is a much larger rendering subsystem than Stick needs for the first Hokusai integration.
- Do not copy ProCraft code without preserving its MIT/Apache notices and attribution.
- Do not promise native parity for every Krita, Photoshop or Clip Studio preset. Their proprietary or application-specific dynamics need format-specific adapters or dedicated engine integrations.

## Format compatibility strategy

| Format | Stick strategy |
|---|---|
| MyPaint .myb | Hokusai dynamic engine; raster fallback retained; .myb entries inside ZIP packs are staged as native source files |
| Photoshop .abr | Existing tip importer and supported metadata mapping; not full Photoshop engine parity |
| Krita .kpp / .bundle | Existing parser and resource resolution; some brush engines remain partial |
| Clip Studio .sut / .sutg | Existing importer; unsupported vendor dynamics must be reported |
| GIMP .gbr / .gih / .vbr | Existing native tip and generated-brush importers |
| Procreate .brush / .brushset / .brushlibrary | Bounded NSKeyedArchiver adapter maps embedded shapes and selected settings; brush-library groups are flattened into brush names. This is not ProCraft's native engine and does not preserve every vendor dynamic |
| PNG and other image tips | Raster stamp brushes |

The keyed adapter is now present for .brush, .brushset and .brushlibrary after bounding archive/resource reads and testing embedded-shape recovery. Further work should expand format fixtures and improve library grouping, not replace the adapter with unbounded extraction. A successful file selection must never silently turn an unsupported preset into a generic round brush.

## Validation gates

- Canvas preview and PNG/video export must use the same Hokusai stroke path.
- Old project files and old custom-brush metadata must continue to load.
- Invalid JSON, NaN settings, excessive curve points, oversized files and pathological render bounds must fail safely and fall back to the existing raster tip.
- Test pressure ramps, single taps, short strokes, long curves, large brushes, erasing, transparency and repeated save/reopen.
- Measure live frame time on low-end integrated graphics and on a midrange desktop before enabling expensive presets by default.

## Follow-up: keyed brush adapter

An independently implemented, bounded NSKeyedArchiver reader using the Rust plist crate maps embedded shape, name, author, size, spacing, opacity, flow, basic pressure and orientation into Stick's stamp engine. It supports `.brush`, `.brushset` and nested `.brushlibrary` archives with embedded shapes. Library groups are represented in names, not yet a dedicated library UI; archive order is alphabetical. Original source is retained. Stock-only resources without embedded shape are rejected; the adapter does not execute archived classes or external engines. Embedded grain and `Sub01` secondary tips are retained; selected overall/size/opacity pressure curves and HSV jitter are approximated, while `dynamicsMix` maps to Stick's release-time color pickup rather than live Procreate wet mixing. Exact proprietary rendering and external engine behavior are not implemented. Archive count, metadata size and cumulative expanded bytes are bounded. Synthetic keyed-archive fixture covers mapped fields and missing-shape rejection.

## Follow-up: Photoshop ABR descriptors

Vendored ProCraft's standalone ABR reader from commit `e2450d559a711df9ced8884bbda577d55186f2b8` under MIT, with attribution and its original parser tests, including damaged-file tests. Stick maps real sampled/computed tips, diameter, spacing, angle, roundness, fixed flips, basic pressure, tool opacity/flow and lateral scatter. Original ABR files remain available; unsupported dynamics are reported. Dual masks now support mapped blend modes and an optional independent secondary-stamp stream with count, count jitter, scatter, pressure control, size jitter and deterministic flips. Grain, wet mixing, nonlinear curves, exact transfer and secondary tilt-only dynamics remain unsupported. Legacy preview reader remains a compatibility fallback. No ProCraft GPU code is included.

## Follow-up: pressure response curves

Custom brush metadata now includes optional overall, size and opacity response curves with serde defaults for legacy libraries. The keyed brush adapter resolves the archived NS.objects point strings and accepts at most 64 strictly increasing finite normalized points per curve. The shared stamp emitter composes the overall curve with the size/opacity curve, using piecewise-linear interpolation in both preview and export. Invalid curves keep the old linear response. This is not exact vendor spline interpolation and does not affect the Hokusai path. Fixes the ABR source-format label regression without weakening the mixed ZIP test. Grain rendering and a curve editor remain separate work.

## Follow-up: embedded grain resources

ABR and keyed .brush/.brushset/.brushlibrary imports retain embedded grayscale grain separately as grain.png and persist scale/depth/inversion. Registration builds a bounded, bilinearly sampled, repeating alpha mask from the original normalized tip and texture. ABR's each-tip flag maps to tip-local versus canvas-fixed grain; keyed Procreate grain remains tip-local. Preview and export consume the same runtime mask, and canvas-fixed grain is sampled in project coordinates. This is not a full paper-texture system: pressure-dependent texture depth, vendor-specific texture blend modes and live wet paint remain unsupported. Old libraries without grain metadata keep their original output; reimport existing vendor presets to enable the new mapping. Tests cover depth, inversion, coordinate mode, ABR texture mapping and metadata round-trip.

## Follow-up: dual brush stage 1

ABR secondary descriptors and keyed Sub01 brush folders now produce an independent secondary tip resource (`dual_tip.png`). Metadata retains relative size, angle, strength and original blend-mode label. The runtime combines the primary tip and secondary tip in a bounded bilinear local coverage intersection, after grain, once per library registration. The same combined mask is used for preview and export. This stage originally provided a bounded local mask-combination path. The later dual-blend update adds supported ABR blend mappings to this legacy mode, while the independent secondary stream remains an opt-in mode. Keyed Sub01 folders are not treated as independent brushes at the root. Tests cover mask combination, strength, rotation, ABR mapping and metadata round-trip. Existing installed brushes require reimport for newly mapped source metadata.

## Follow-up: wet pickup stage 1

Keyed dynamicsMix and explicit MyPaint smudge base values enable an approximate color-pickup pass on release for ordinary stroke-only layers. Previous strokes are replayed into a bounded crop; each primary dab samples premultiplied backdrop color, mixes into a reservoir and deposits an alpha-composited overlay. The resulting embedded raster patch is stored in the document; exports and reopened projects use the baked result. Selection clipping and symmetry are handled at commit; symbols, layer effects, background/media/text layers are rejected rather than sampling the wrong backdrop. Live dragging remains the old stamp preview, not live wet mix. This does not implement erasing, alpha removal, full MyPaint smudge curves, spectral mixing, or exact vendor semantics. Existing presets require reimport. Crop, stroke count, sample count and pixel work have explicit limits. Tests cover pickup and source-over composition.

## Follow-up: color dynamics stage 1

ABR hue/saturation/brightness jitter and keyed stroke/dab hue/saturation/lightness/darkness settings are mapped to normalized HSV amplitudes. Stable stroke tokens seed deterministic variation, with separate per-stroke and per-dab random values. A bounded shared raster path composites dabs in original order for preview and export; the preview replaces its texture on changed samples. Oversized strokes use the existing single-color fallback. Vendor lightness/darkness and brightness are approximated as symmetric HSV value jitter. Foreground/background mixing, stylus-driven color curves, wet-pickup combination and exact proprietary color semantics remain unsupported. Existing presets require reimport. Tests cover deterministic variation, sanitization, serialization and ABR mapping.

## Follow-up: Brush Studio stage 1

A non-destructive editor for normalized imported stamp brushes offers size, spacing, opacity, flow, rotation, scatter, scale, tip choice, render mode, pressure amplitudes and three-point curve replacement, embedded grain/dual settings, HSV color jitter, and wet pickup. It renders a bounded dry pressure-ramp sample locally without altering the runtime library. Save creates a new brush ID and copies its resources, then persists the library; native MyPaint presets are excluded because these sliders cannot modify the Hokusai engine. Existing drawings keep their old ID. Library persistence no longer deletes the old file before rename. Freehand testing, full spline editing, native MyPaint editing and live wet preview are not included.

## Follow-up: Brush Studio stage 2

Adds a dry freehand test pad with simulated pressure, test color, clear and stroke undo. It reuses the shared stamp raster path, keeps at most four strokes of 96 samples each and throttles drag-time redraws. The pressure ramp remains available. Each pressure curve has a graph, editable normalized X/Y points, insertion in the widest interval, removal and reset to linear; existing curves are not truncated. New points are limited to 16, imported curves up to 64 remain editable. This is not hardware-pressure capture, a wet preview, or native Hokusai preset editing. Preview width remains capped at 64 pixels. A unit test checks interval selection. No project changes occur while testing.

## Follow-up: canvas-fixed grain

Grain metadata adds an optional canvas-fixed flag (legacy defaults to tip-local). ABR texture-per-tip selects tip-local vs project-coordinate sampling for newly imported brushes; the Brush Studio checkbox allows either mode for embedded grains, including keyed brushes. Fixed texture repeats in project pixel coordinates independent of dab size and orientation. The shared ordered raster path applies it per dab in preview/export and in dry Studio tests; wet pickup also samples the same coordinates. The existing bounded-raster fallback can omit fixed grain on oversized strokes; exact vendor paper blending and tiled large-stroke rendering remain follow-up work. The dynamic raster texture cache is limited to 12 entries or 32 MiB (one entry minimum). Tests cover periodic/negative coordinates, inversion, legacy defaults and ABR mapping.

## Follow-up: independent dual-tip stamp stream

Dual metadata gains backward-compatible optional fields: independent (default false), relative spacing (default 1.0), scatter, count (1–16), count jitter, both-axis scatter, pressure-controlled count/scatter, size jitter, X/Y flips, follow-stroke rotation and angle jitter. Legacy ABR dual presets continue to use mask mode by default. Users can opt into an independent secondary dab stream in Brush Studio; it has its own spacing multiplier and scale, deterministic scatter/count variation, pressure response inherited from the primary brush, random flips and optional stroke-following rotation. The shared ordered raster path composites both streams for preview/export and wet pickup, while preserving the primary tip's normal renderer for legacy presets. Dry Studio preview uses the same stream. This is not yet full Photoshop/Krita parity: secondary tilt-specific dynamics, separate secondary tip collections and live wet mixing remain unsupported. Raster path bounds remain in force. Existing JSON metadata deserializes with legacy behavior.

## Dual stream verification

The dual stream has dedicated regression coverage: legacy JSON defaults to mask mode; new metadata round-trips; independent secondary stamps preserve a stable seed across redraw/export; changing spacing alters only the secondary stream; count and pressure controls are deterministic; and both streams change the shared raster output. Wet pickup now consumes both primary and independent secondary stamps in the same ordered stream.

## ProCraft secondary brush settings

The ProCraft BrushFile format stores the secondary as a complete `Sub01` brush file, including its own shape, spacing and scatter settings, while dual blend mode belongs to the parent. The ABR mapping now retains the secondary's relative spacing and scatter in the normalized dual metadata. It deliberately leaves independent stamping disabled by default, preserving the existing Photoshop-style mask behavior; users can opt into the independent stream in Brush Studio. The mapping test verifies relative spacing and scatter preservation.

## Dual preview and export paths

For ordinary dual-only strokes, preview uses separate GPU meshes for the primary and secondary streams, and export stamps both masks directly into the target pixmap. This avoids the 4-megapixel temporary-raster ceiling for long dual-only strokes. When color dynamics or canvas-fixed grain are also active, the ordered bounded raster path composites both streams. Wet pickup likewise replays both streams inside its bounded crop. A regression test confirms that the shared raster path contains the secondary coverage in addition to the primary.

## Dual brush blend, scatter count and pressure controls

The legacy Photoshop-style dual-mask path now combines primary and secondary coverage using the retained ABR dual blend key. Supported mappings include Normal, Multiply, Darken, Lighten, Screen, Overlay, Soft Light, Hard Light, Color Burn, Color Dodge, Linear Burn, Hard Mix, Difference, Exclusion, Subtract, Add and Divide; unknown or height-only keys fall back to Multiply and are called out in the compatibility note. Blend mode is exposed in Brush Studio while legacy mask mode is selected.

The independent secondary-stamp mode now retains and applies scatter count (1–16), count jitter, both-axis versus perpendicular scatter, pressure-controlled count/scatter, size jitter and deterministic X/Y flips. The secondary uses the primary brush's pressure curves for size and flow, matching ProCraft's dual-stroke model. ABR import maps the secondary's scatter and supported dynamics; unsupported tilt-only controls remain explicit in the import note.

## Long secondary stroke budget

The independent secondary sampler reserves its total stamp budget across the full path, taking Count into account before sampling centers. This prevents high-count live previews from dropping the tail. Preview retains the existing 8,000-secondary-stamp budget; direct export is bounded at 64,000 secondary stamps rather than potentially 320,000. On extreme paths density is reduced to preserve both endpoints; short ordinary strokes retain their configured spacing and count. A regression covers a 40,000-unit path with Count 16, several small budgets, zero budget and export.

## Imported texture cache lifecycle

Custom primary and secondary RGB tip textures and brush icons share a per-egui-context LRU with a 64 MiB RGBA payload budget and 256-entry limit. Runtime register, refresh and removal advance a process-local generation; the next tip/icon lookup discards stale entries. The generation also participates in dynamic-raster signatures and native Hokusai stroke cache identities, preventing stale brush preview after a preset is changed. Raster caches retain their existing independent limits. The budgets count resident cache payload, not transient uploads or all process/GPU allocations. Regression tests cover LRU recency, byte and entry limits, generation invalidation and actual texture handle reuse.

## Primary stamp dynamics

The primary stamp engine and Brush Studio now expose size/angle jitter, count (1–16), count jitter, one- or two-axis scatter, pressure-controlled count/scatter, and random horizontal/vertical flips. The ABR adapter maps enabled shape dynamics and supported scatter controls. The existing single-stamp renderer remains unchanged for default dynamics; new settings are serde-defaulted for legacy libraries. Preview, export, dry studio and wet pickup share the stamp emitter. Advanced stamps use stable stroke seeds and an endpoint-aware budget (64,000 primary export stamps, existing live budget). The mapping approximates vendor behavior; roundness, opacity/flow jitter, and tilt-only controls are not mapped. Existing imported ABR presets can be reimported to pick up these fields; no automatic destructive migration of Studio copies is performed.

## Primary transfer and roundness

Brush Studio and the shared primary stamp emitter now support opacity jitter, flow jitter, flow pressure/minimum, and roundness jitter/pressure/minimum. Jitter uses deterministic independent per-stamp seeds and reduces the respective factor toward a configurable floor. Flow and roundness pressure follow the overall pressure curve. The roundness factor scales the existing tip's minor-axis dimension (relative vertical scale); ABR minimum roundness is converted relative to the tip's baked base roundness. ABR shape/transfer flags gate imported values. These controls feed preview, export and wet pickup using the same stamp properties. This is an approximation: opacity and flow multiply per dab, not Photoshop's separate stroke-opacity accumulation ceiling, and tilt-only controls are still unsupported. Default dynamics retain the existing renderer. Three additional tests cover factors, actual emitted stamp geometry/alpha, metadata and ABR mapping. Reimport old ABR presets to recover newly mapped fields.

## Advanced texture dynamics

Grain metadata now preserves depth pressure, minimum depth, deterministic per-stamp depth jitter, and brightness/contrast. Tone correction is applied only to a runtime copy of the original grain resource; static tip-local textures keep the inexpensive baked mask path. Varying-depth tip-local and canvas-fixed textures share the bounded per-pixel dry raster and wet pickup samplers, with depth computed once per stamp. Pressure uses the overall pressure curve and the existing dab-radius-derived input. ABR imports map per-tip depth controls and approximate tone corrections; other stylus controls, vendor texture blend modes and whole-stroke jitter remain unsupported. The existing coordinate approximation (each_tip -> tip-local) is retained, not exact Photoshop paper behavior. In extreme strokes that exceed the dynamic raster budget, the existing direct-draw fallback may omit varying grain; this remains a limitation. Legacy presets retain neutral defaults. Tests cover depth floors, deterministic depth, raw-mask preservation, local/canvas sampling and ABR import.

## Texture mask blend modes

GrainDynamics now retains a serde-defaulted blend enum: Multiply, Darken, Subtract, Linear Burn, Overlay, Soft Light, Hard Light, Color Burn and Difference. The same coverage-only operator applies to baked local grain, dynamic local grain and canvas grain in dry and wet paths. Depth interpolates from original coverage; results cannot exceed the original tip coverage. This is an alpha-mask approximation, not a Photoshop RGB/layer blend. ABR supported keys map to the enum, while unknown/height modes fall back to Multiply and are reported. Legacy Normal remains the existing Multiply approximation. Three regression tests cover the envelope, neutral depth, agreement at texel centers and ABR mapping.

## Adaptive dry raster resolution

The shared dry dynamic raster now tries full resolution first, then integer downsampling steps 2, 4, 8 and 16 only if the existing 4096-side, 4 Mi-pixel or 24 Mi-pixel stamp-work budgets require it. Preview, Studio and export restore the original project-pixel extent; canvas grain samples are evaluated at original project coordinates. Actual texture-cache accounting uses the allocated raster dimensions. This avoids dropping dynamic texture/color outright for moderately oversized strokes. Reduced resolution can soften or alias fine texture and tiny dabs; extremely oversized strokes still use the existing direct-draw fallback. Wet pickup retains its full-resolution bounds and does not downsample. Regression coverage checks a long textured stroke, texture presence, dimensions and transform placement.

## Brush Studio resource editor

Normalized stamp presets can add, replace, remove and reorder up to 32 primary tips, and add/replace/remove a grain or secondary tip. Images are decoded with the existing bounded image decoder and reduced to 512 px maximum side. Tip images use alpha or inverted luminance; grain uses luminance. Session-owned masks remain in memory; replacement/removal prunes unused masks, Reset and Cancel do not touch stored files. Preview and Save as new brush resolve the same masks; install writes owned PNG copies and regenerates the icon after primary-tip edits. Future source-conversion migrations skip Studio copies to preserve authored resources. This is not a global shared resource catalog and native MyPaint editing remains unsupported. Also corrected the texture-blend UI fallback String type from the previous failed CI. Tests cover resource ownership, replacement, reorder, removal, settings retention, reset pruning and invalid inputs.

## Brush library organization

Imported presets now have serde-defaulted group and favorite metadata. The sidebar supports case-insensitive multi-word search across name, group and source format, group and format filters, favorites, and pages of 48 imported brushes. Assign a new or existing group from the selected brush panel; context menus move brushes between existing groups or ungroup them and toggle favorites. Groups are flat and exist while at least one brush belongs to them. New keyed brushlibrary imports retain their source group; older presets default to ungrouped. Studio copies inherit their group but not favorite status. Organization writes metadata transactionally without rebuilding runtime masks or changing brush IDs. Hidden bulk-delete selections are cleared when filters/pages change and pruned to the visible page. Built-in presets remain outside these filters. Regression coverage checks legacy metadata, case-insensitive grouping, combined filters and invalid names. Global resource sharing, nested folders and portable collection packages are separate future stages.

## Portable Stick brush packs (v1)

The library can export the active normalized brush or all brushes matching current filters (not just the visible page), and import a `.stickbrushpack` into new IDs. The ZIP contains a versioned manifest, bounded raw grayscale tip/grain/dual pixels and optional RGBA icons. Device paths, original vendor files, IDs and personal favorite flags are excluded; group names and normalized dynamics are preserved. Resource names are generated and checked against the manifest, duplicate/unexpected members are rejected, and nothing is extracted by archive path. The import validates all members before creating files, bounds expanded payload to 128 MiB, manifest to 2 MiB, and brush count to 128, and rolls back newly created directories if installation or metadata saving fails. Native MyPaint and disabled presets are explicitly rejected for export. The existing Studio copy migration rule protects normalized portable presets. This is not project/brush-ID migration or a lossless vendor source archive. UI import/export is synchronous. Two tests cover round trip and invalid paths/dimensions.

## Shared normalized mask resources

New vendor imports, Studio copies, portable packs and source rebuilds store normalized primary, grain and secondary masks in the application-owned `shared_masks_v1` directory. SHA-256 identifies the dimensions and raw grayscale pixels; an existing PNG is verified before reuse, and new files are published from a temporary file. Each preset retains its own settings, original source and icon. Removing a preset does not delete shared masks; older local mask paths remain supported and are not bulk-migrated. No automatic garbage collection is performed (unreferenced masks, including failed pack staging, may remain). The runtime interns identical final primary and independent secondary masks using Arc/Weak; static grain and dual transforms happen before interning, so edits cannot affect another brush. Weak entries do not retain pixel memory; the lookup table is capped at 8192 entries. Dynamic grain and GPU textures retain their existing separate allocations. Tests cover disk reuse, corruption detection, independent lifetime and weak runtime reuse.

## Path-based brush input (stage 1)

The bounded dab visitor exposes cumulative project-space arc length without changing the serialized stroke format or existing callbacks. Primary dynamics can lock orientation to the initial tangent, smooth follow-stroke orientation over a configurable distance using shortest-arc interpolation, and independently taper size and flow over an absolute project-pixel distance. Defaults leave the legacy renderer unchanged; the advanced path shares preview/export/wet stamp generation. Direction smoothing is evaluated at sampled dabs and can vary slightly with preview/export sampling density. A zero fade distance disables taper; size remains bounded by the minimum dab radius. The egui backend currently forwards position and best-effort pressure, not physical tilt, barrel rotation or timestamps per saved point, so true velocity and tilt controls are not implemented or simulated. Existing ABR direction mapping is unchanged; vendor fade-step semantics are not mapped. Tests cover bent-path distance across budgets, actual stamp fade and orientation, and angular wraparound.

## Native tablet input (experimental Windows Ink, stage 1)

A Windows-only, opt-in monitor attaches a message subclass to eframe's root HWND on its owning UI thread. It observes primary pen WM_POINTERDOWN/UPDATE via GetPointerPenInfo, converts screen coordinates to client pixels, honors pressure/tilt/rotation validity masks and forwards all messages unchanged through DefSubclassProc. No global hook, driver installation or input interception outside the Stick window is used. The subclass is removed on disable/drop/window destruction. Fresh native pressure is only used for an egui active Touch event with a matching pointer ID and position (16 logical pixels, 250 ms), preserving existing touch/mouse fallback. The tablet settings display reported channels, but tilt and rotation are not yet stored or used by stroke rendering. Windows Ink must be enabled in the driver's settings where applicable; WinTab-only devices are not supported by this layer. Physical device compatibility and DPI behavior require hardware testing. References: Microsoft GetPointerPenInfo, POINTER_PEN_INFO, SetWindowSubclass, DefSubclassProc, RemoveWindowSubclass; the implementation does not copy third-party code. Regression test covers matching ID, DPI-scaled coordinates, staleness and mouse fallback.

## Tablet contact isolation

The pressure tracker now locks the nearest eligible touch identity (device ID plus touch ID) for the primary-pointer press, preferring a fresh matching native pen. Unrelated touches cannot overwrite the active pressure or end the stroke. Release/cancel from the selected contact is accepted even when outside the position-matching radius; the lock remains until the primary pointer is released to prevent another finger taking over the stroke. No native sample is used without a matching egui touch event. Tests cover multi-touch and cross-device isolation, distant release and native-pen priority. This does not add native tilt/rotation to the serialized stroke yet, and hardware compatibility still requires physical device tests.

## Persisted native pen pose (experimental)

Optional per-point Windows Ink tilt axes and barrel rotation are captured only from a fresh native sample matched to the selected touch contact and near the sampled pointer. Legacy points omit the field; no data is fabricated for a mouse. Stroke interpolation (including eraser splits, resampling and curve fitting) interpolates measured axes and shortest-arc rotation; when only one endpoint has a channel the nearest endpoint determines availability. Primary normalized brushes expose tilt size growth, tilt flattening, and additive barrel rotation in Studio. Both axes are required to compute tilt magnitude. Default controls are neutral. The common stamp sampler applies these controls during replay and export; the dry dynamic raster cache includes pose. This is not yet vendor-specific ABR tilt mapping, tilt azimuth mapping, native Hokusai pose, physical velocity, or WinTab support. Input sampling is frame-coalesced; native pose is not a full history of hardware packets. Physical device and canvas transform behavior still need validation. Tests cover JSON compatibility, pose interpolation and stamp geometry.

## Document-space tilt direction

New native pen samples convert measured tilt slopes from screen to document axes using the same inverse rotation and reflections as canvas coordinates. Symmetry copies reflect the stored axes too. Barrel rotation remains an additive offset; its sign is reversed for a single reflection, not for canvas rotation. Missing channels are not invented. The opt-in primary tilt-direction control uses projected tilt azimuth instead of path orientation when both axes are present and the projection is nonzero; otherwise existing direction behavior is retained. Legacy stored values are not migrated because their original view transform is unknown. Actual hardware axis conventions and barrel behavior still require device validation. This is not native WinTab, velocity, Hokusai pose support, or a claim of exact Photoshop parity. Tests cover transformations, missing axes, and emitted stamp orientation.

## Frame-timed velocity dynamics

Freehand normalized-brush input stores optional document pixels/second alongside pen pose. The estimator uses elapsed egui frame time and the bounded contact path, not assumed sample frequency. It resets at contact boundaries, off-canvas batches and invalid/long intervals; first samples without elapsed time have no speed. One estimate is shared by the batch, so this is not hardware packet velocity. Mouse and pen can both provide measured movement without inventing tilt. Optional speed is validated, interpolated and persisted with the existing input channels and included in dynamic raster cache signatures. Studio offers reference speed and independent fast-movement size/flow reductions, neutral by default and when speed is missing. Recorded speed stays in original document units after later geometric edits. Tests cover timing, bent paths, reset, serialization, interpolation and emitted stamp effects. Physical input, zoom/rotation changes during a stroke, and frame-rate variability still need real-device validation. WinTab and native MyPaint velocity mapping remain separate work.

## WinTab discovery foundation

The Windows tablet settings expose an explicit **Check WinTab driver** diagnostic. It loads the system-directory Wintab32.dll dynamically, requires the basic context/packet exports, queries WTInfoA(0,0,NULL), and releases the library. The check runs in a single background worker only on request, with distinct states for missing/blocked library, missing exports, unavailable interface, detected interface and worker failure. A stalled driver cannot block the editor's UI; another check cannot be started while the current one is pending. No WinTab context or packet reader is installed yet, and Windows Ink and mouse behavior are unchanged. The interface responding is not proof of a connected device or pressure support. Actual WinTab context creation, packet layouts, device axis normalization, input arbitration, and physical tablet testing remain necessary.

References: [Wacom WinTab basics](https://developer-docs.wacom.com/docs/icbt/windows/wintab/wintab-basics/), [WinTab API reference](https://developer-docs.wacom.com/docs/icbt/windows/wintab/wintab-reference/), [Microsoft LoadLibraryExW](https://learn.microsoft.com/en-us/windows/win32/api/libloaderapi/nf-libloaderapi-loadlibraryexw).

## WinTab capability diagnostics

The explicit worker probe now reads the documented interface version and reported device count, and inspects up to sixteen device categories for native X/Y and tip-pressure ranges, maximum packet rate, packet-data mask and orientation/rotation range availability. Unknown or malformed data remains unknown; degenerate pressure ranges are rejected. Fixed-width reads require the documented byte size and use a bounded aligned buffer sized from WTInfo's largest-category query. This still trusts the installed native driver's ABI and does not isolate a faulty driver in a separate process. No input context is opened; no cursor, pressure or pose data is injected into drawing. The report is a snapshot, not a live device inventory. Tests cover malformed axis ranges and bounded enumeration. Reference: https://developer-docs.wacom.com/docs/icbt/windows/wintab/wintab-reference/.

## Experimental WinTab context and packet test

An explicit fifteen-second diagnostic can open a default system context on the owning UI thread. It requires a concrete supported device and an exact absolute packet ABI for timestamp, cursor, buttons, X/Y and normal pressure. The context opens disabled, validates the effective layout via WTGetA, then enables polling. System cursor control is preserved; unsolicited packet messages are disabled. Polling rechecks the layout and reads at most 64 packets per update. The context is closed by RAII on errors, focus loss, timeout, manual stop or app exit before unloading the DLL. The UI reports total packets and the latest raw values. A virtual default device is deliberately rejected for now rather than guessing its layout. The trusted installed driver is not sandboxed and can block native calls on the UI thread; the 15-second limit is checked between calls. No packet is injected into drawing and no Windows Ink arbitration or pressure normalization is claimed. Tests assert fixed ABI offsets and validate packet-mask/mode rejection. Physical device verification remains required. Reference: https://developer-docs.wacom.com/docs/icbt/windows/wintab/wintab-reference/.

## WinTab normalized packet diagnostics

The packet session reads the selected device's normal-pressure range and records the verified effective context output origin and signed extents after opening. X/Y and pressure are converted independently to optional unit values (0..1); zero pressure is valid, but missing ranges, zero extents and out-of-range samples are unavailable rather than clamped or guessed. Widened arithmetic handles signed/reversed axes without overflow. A change to the effective device, coordinate mapping or packet layout ends the session rather than interpreting queued packets using a different mapping. The diagnostic UI shows raw and normalized values. Coordinates are normalized context output coordinates, not screen or document pixels; screen mapping, cursor-contact identity, source arbitration and live stroke integration remain separate work. No second drawing path or synthetic pointer events are introduced, so WinTab diagnostics cannot themselves emit duplicate strokes. Existing Windows Ink and egui mouse/touch paths are unchanged. Two unit tests cover reversed, extreme, missing and invalid ranges. Reference: https://developer-docs.wacom.com/docs/icbt/windows/wintab/wintab-reference/.

## WinTab window-coordinate correspondence

For the default absolute system context, a fresh last packet is treated as a candidate screen-pixel location (per Wacom's system-context documentation). ScreenToClient converts it and the actual system cursor into the same window coordinate system, then egui's pixels-per-point gives logical client points. Both points must be inside the client rectangle; invalid DPI and relative system contexts are rejected. Distance within 16 logical points is reported as a diagnostic match only. Counts are per nonempty polled batch, not per hardware sample; missing or outside positions count as unmatched. The current position clears when no fresh packet arrives, on stop and on failure. Changes in system mapping now invalidate the session along with device/output changes. This neither establishes contact identity nor changes the application's drawing source. Do not scale the normalized digitizer coordinates directly onto the canvas or use cursor proximity alone to infer a pen press. Real device, multi-monitor and DPI QA is needed before live source arbitration. References: https://developer-docs.wacom.com/docs/icbt/windows/wintab/wintab-basics/ and https://developer-docs.wacom.com/docs/icbt/windows/wintab/wintab-reference/.

## WinTab cursor mapping and shadow source arbitration

Corrected the prior diagnostic assumption: packet output and system cursor scaling are independent. The WinTab specification uses the absolute extent magnitude for the output interval and the extent signs for orientation. The mapping now converts between the reported packet and screen spaces with that convention, validates against the real cursor and rejects relative/degenerate contexts. Added PK_STATUS to the exact packet ABI and rejects proximity-out, queue-error, margin and outside-grab status for contact matching. Bounded per-device cursor enumeration reads the normal-pressure physical button and physical-to-logical button map instead of assuming tip bit zero. Unknown mappings remain unknown. The shadow arbitration selects existing input if pressure is already available or a new press has no matched fresh positive-pressure tip candidate. Otherwise it locks the candidate cursor for the press. Missing data, conflicting existing pressure or cursor changes invalidate the trial until release. This runs alongside the existing drawing path, never injects events or replaces pressure/pose. A polled batch is not proof of physical source identity or hardware freshness; multi-monitor/driver tests and actual live input integration remain necessary. Tests cover signed scaling, tip maps and the source lock. Reference: https://developer-docs.wacom.com/docs/icbt/windows/wintab/wintab-reference/.

## Opt-in WinTab brush pressure trial

The tablet panel now has a separate, explicitly initiated fifteen-second **Test WinTab brush pressure** session. Ordinary packet diagnostics and the default application behavior remain unchanged. A fresh unsaturated packet batch with a mapped tip contact, normalized pressure and matching cursor is required at the beginning of an unambiguous primary press with the raster Brush selected and pressure enabled. Existing pen pressure takes precedence at selection. During that press only, the same cursor's WinTab pressure flows through the existing pressure sensitivity curve and freehand renderer; no new pointer events, second stroke stream or native tilt are synthesized. A missing packet can retain pressure for up to 80 ms only within one logical point of the last matched location; moving without valid data, conflicting pressure, a cursor change, a disabled trial or ambiguous input interrupts the contact. The interrupted/releasing trial supplies zero rather than full mouse pressure, finalizes without an artificial endpoint and cannot restart until release. No setting is persisted. This is intentionally experimental: matching is heuristic, pressure is frame-coalesced, the driver may block native calls, and hardware testing, packet timestamp/identity validation and a production persistent input mode remain open. Tests cover opt-in, precedence, release, interruption and no mid-press fallback.

## WinTab serial and timestamp validation

The fixed-width absolute packet ABI now includes PK_SERIAL_NUMBER. Every returned packet, not just the last packet in a bounded batch, is checked for consecutive serial numbers, non-backward driver timestamps, valid status and freshness against the Windows 32-bit tick counter. Wraparound is handled with unsigned modular differences; distinct serials may share one timestamp. A forward gap resynchronizes the sequence but rejects that batch; duplicate/backward serials do not move the baseline. The experimental live path rejects batches older than 120 ms or more than 32 ms ahead of the local tick counter, as well as invalid status or sequence discontinuities. The stationary 80 ms pressure hold accounts for time already spent in the queue. Raw packet diagnostics remain available, including rejected-batch counts and last estimated packet age. This comparison assumes compatible driver and system tick epochs; incompatible drivers fail closed for live pressure rather than obtaining an invented timestamp. The first packet cannot prove continuity before the context started. Native device testing, true packet-to-pointer association and a persistent mode are still required. Three new tests exercise tick wraparound, duplicate/gap rejection and invalid packets hidden within a batch. References: https://developer-docs.wacom.com/docs/icbt/windows/wintab/wintab-reference/ and https://learn.microsoft.com/windows/win32/api/sysinfoapi/nf-sysinfoapi-gettickcount.

## Persistent experimental WinTab pressure opt-in

Added a backward-compatible saved preference, off by default. With pressure sensitivity enabled, the persistent mode opens a context only in the focused foreground window, while no primary press/release is underway, no probe worker is active, and no previous live contact is locked. Unlike the manual tests it has no 15-second limit. Losing focus or changing the window handle closes the context and clears candidate data; returning to an idle foreground window can reopen it. Turning the option or pressure sensitivity off closes the persistent context. Open/poll failures latch until the effective opt-in is turned off and on, preventing repeated native driver calls every frame. Manual tests and the persistent context are mutually exclusive. Existing source priority, packet validity checks and no-mid-contact-fallback behavior remain in force. The preference does not replace Windows Ink or mouse input when no valid WinTab candidate is selected. A saved opt-in may call the installed native driver on the UI thread at startup once the window is focused; this is experimental, not sandboxed, and driver hangs cannot be bounded by the session state machine. Real hardware testing remains mandatory. Tests cover open gating and preference serialization/default migration.

## Optional WinTab orientation packets

The session may request PK_ORIENTATION in addition to the baseline pressure mask when device and cursor capabilities report it and the angular axis descriptors provide a nonzero TU_CIRCLE FIX32 resolution. Separate validated 8- and 11-word layouts are decoded from a bounded aligned buffer; unexpected layouts fail closed. Azimuth and altitude are converted into planar tilt slopes in the screen coordinate convention (positive right/down); invalid or inverted altitude is not treated as upright tilt. Twist is independent and stays absent when unsupported. Only a current, matched, timing-valid candidate from the locked WinTab source contributes pose to the existing document-axis transform and brush dynamics; held pressure never invents held orientation. The physical azimuth sign convention, cursor-specific twist availability, context negotiation on different drivers and multi-monitor mapping still require hardware validation. Drivers lacking device-wide orientation retain the pressure-only path. If a driver rejects the extended context, the current session fails closed; retry with a pressure-only context is not yet implemented. Tests cover stride, signed values, angular resolution, unsupported twist and inverted altitude. Reference: https://developer-docs.wacom.com/docs/icbt/windows/wintab/wintab-reference/.

## WinTab context negotiation and idle scheduling

If the driver rejects a requested extended orientation context during opening, effective-layout validation or enabling, the failed context is dropped before one fresh attempt with the baseline pressure-only mask. An initial failure before an extended attempt is not retried, and a failed baseline attempt remains a failure. No automatic layout switching occurs during a live contact or polling; existing failure latching remains. The panel distinguishes baseline, extended and fallback sessions. Empty idle polls now back off from 16 ms to 32 ms and then at most 64 ms; actual pointer movement, touch and primary press/release or a held primary contact bypass the idle deadline. Skipped polls clear per-frame freshness and pose, while the existing bounded stationary-pressure hold remains. Focus and timeout are checked before the skip. This reduces idle driver queries in principle, not a measured CPU benchmark. The native driver can still block calls, and fallback/latency and orientation accuracy need physical device validation. Two tests cover bounded fallback attempts and idle delay boundaries. Reference: https://developer-docs.wacom.com/docs/icbt/windows/wintab/wintab-reference/.
