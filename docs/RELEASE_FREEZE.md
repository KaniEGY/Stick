# Stick Release Freeze — first public brush-engine update

Status: **release blocked by owner manual QA — stability sprint**. Stable publication is not yet authorized by passing QA; the owner has requested release after validation. Keep main unchanged while the candidate is being tested. This is the working handoff for all future chats.

## Scope

Freeze feature additions after development commit 135 (ad235a53f4bb1d2c3789cdc888e59e9bc2772a3e). Preserve the existing brush, Hokusai, ProCraft, FFmpeg, security, persistence, reference sampling and raster performance improvements. Fix release blockers only. Do not implement transformed media, rotated text, symbol sampling, replacement compositing or new GPU production features during this freeze.

Use PR #102, branch feat/brush-engine-hokusai-procraft-security-20261206. Last fully green CI at freeze entry: commit 134, run 48192493815, 587 ordinary tests and 8 release raster benchmarks, GPU adapter probe SKIP. Commit 135 run 48199181687 was in progress at freeze entry. A newer full candidate CI supersedes it; do not count cancelled runs as success. Current public release at freeze entry: v4.1.1.472. Keep Cargo.toml version 4.1.1 for this release to preserve existing numeric updater convention; GitHub run number distinguishes builds.

## New CI policy

- Fast: draft PR (other than release-freeze PR #102) runs all ordinary unit/compatibility tests and Clippy. No Release EXE, performance probes, package or artifact. This deliberately retains all ordinary tests because they share one application binary; use targeted tests locally during editing.
- Full: PR #102, ready-for-review PRs, manual runs, main pushes. All ordinary tests, Clippy, release build, raster benchmarks, experimental GPU probe, package verification and Windows artifact. A ready-for-review event triggers full CI; converting back to draft restores fast mode for future PRs.
- Release: stable publication only after full checks on main, on push or explicitly opted-in manual dispatch. Default manual dispatch is validation-only. Main pushes still publish automatically, so never merge a candidate until manual acceptance. The historical live updater smoke check necessarily runs after the release is visible; if it fails, investigate immediately and stop further promotion. A full CI green alone is not sufficient for manual acceptance.
- Use pinned Rust dependency caching, excluding workspace crates and Cargo binaries; keep latest-commit concurrency cancellation. Cache benefits must be measured; no assumed speedup.
- Batch coherent changes and push only after review. No force push. Recheck exact branch and PR HEAD before each write. Avoid duplicate chats modifying the same frozen branch.

## Required gate (record exact candidate SHA, run URL and evidence)

- [ ] Full Windows candidate CI green, including package and artifact.
- [ ] Inspect changed-file security/persistence/FFmpeg/collaboration paths; no unresolved high-impact regression. Verify limits and old-project compatibility; no new feature work.
- [ ] Download Stick-Windows from the matching successful Actions run. Verify executable SHA-256 against SHA256SUMS.txt. Run in a separate test folder on Windows; use copied projects, not production originals.
- [ ] Open/create/save/reopen a representative older project; check undo/redo, timeline holds, recovery, export PNG/video; new schema 7 files may not be readable by older releases, so keep old copies.
- [ ] Draw ordinary pen, watercolor, marker and representative imported brushes; test zoom/pan, opacity, selection/fill and eraser; no crash, data loss or severe rendering regression.
- [ ] Test real stylus pressure and longer strokes on available hardware; note hardware limitations. GPU experimental path stays disabled for production.
- [ ] Import/export video with FFmpeg; cancel/discard and re-open. Exercise a representative long video, verify audio/frame synchronization and cleanup.
- [ ] Two authorized PCs: correct/wrong password, join/leave, drawing/frame sync and reconnect over trusted network; do not claim encrypted application transport.
- [ ] Inspect release notes, license, update ZIP and manifest; check latest public release is unchanged until promotion.
- [ ] Only after all applicable gate items are evidenced and blockers fixed: mark PR ready, verify latest full run still matches HEAD, merge with expected SHA (owner already requested this release). Verify main full CI, stable tag/assets and historical updater live check. If branch advances or an essential test is missing, stop and report. Never claim a release was published until GitHub confirms it.

No physical Windows GUI/tablet/network QA has been performed by the assistant. The owner can test the candidate from the Actions artifact; absence of hardware/network evidence is an explicit release blocker, not a passed test.

## After first stable release

2. Brush Engine Expansion: Krita/Photoshop, Procreate/MyPaint fidelity, Brush Studio/library UX, Hokusai dynamics. Batch coherent phases.
3. Advanced Rendering: transformed reference sources, replacement compositor, persistent raster object, large-canvas optimization and measured GPU/CPU parity before production GPU.
4. Continue targeted security, FFmpeg, persistence and installer/updater QA per release. Prefer small independently releasable versions rather than holding all features for one huge update.

Update this file and the copyable handoff after each phase. Do not merge future feature work without the owner's approval for that release.

## Manual QA report and revised stabilization scope (Commit 137)

Owner tested the prior build and reported many brush problems, increasing lag/freezing after drawing many strokes, timeline glitches and UI quality issues. These are real release blockers despite green CI. Do not merge or publish stable. Owner also requests Animated Brush in both Drawing and Animation workspaces: subtle persistent line jitter and width variation after drawing. Do not implement it on an unstable renderer. Plan it as a deterministic time/frame-based effect (non-destructive original points, preview and export consistency, bounded repaint, compatibility and undo tests); PNG uses a defined still phase, animation exports use frame time. Defer UI redesign and animated brush to an independently testable follow-up; prioritize brush correctness, long-session performance and timeline interactions first.

Commit 137 addresses two inspected potential contributors: undo/redo retained full-project clone payloads are estimated and capped to a 128 MiB target, preserving at least nearest step per nonempty direction (single huge snapshot may exceed target; oldest history can be shortened). This is not an RSS cap and cloning a current large project still costs time. Virtualized timeline ruler/cell IDs now use absolute frame and layer addresses rather than allocation order; unhandled pointer release cancels stale drag. Thumbnail fill vertices and media/text drawings now consume the existing per-cell preview work budget; media max 64, text max 12. These are targeted fixes, not proof all user-reported issues are solved. CI pending. Next measure dense-stroke redraw/commit/undo and inspect brush-specific failures and timeline drag/hold/tween interactions; verify candidate on owner Windows before release. Collect specific reproduction steps/screenshots when available, but continue automated fixes independently. Do not increase scope to the deferred large-canvas/brush compatibility roadmap before stable acceptance.

## Dense stroke stability: cache admission and history ownership (Commit 138)

Commit 137 full CI run 48204415094 (job 147964555779, build 608) passed 590 ordinary tests, 0 failed, 10 ignored; eight release raster benchmarks, Windows build, Clippy, package verification and artifact upload passed. GPU probe SKIP (no compatible adapter). Owner-reported manual blockers remain open. No stable release.

Replace FIFO eviction during brush geometry redraw with frame-scoped admission: retain exact matching previous-pass entries, refuse new entries when 4096 entries / 24 MiB estimated payload would be exceeded, reclaim unseen entries between passes after pressure. Oversized entries still bypass retention; exact geometry equality and live-stroke bypass unchanged. This prevents a repeated sequential scan from evicting its entire working set on every redraw. It does not cache final meshes, remove per-point hashing, or bound total app RSS; uncached strokes are still prepared and painted. Undo/redo now moves the outgoing project into the opposite stack instead of cloning it, preserving moisture and editor metadata, retention limits and existing cache invalidation. Normal pre-edit snapshots still clone the document. Add allocation-identity regression and a 5000-stroke cache reuse/eviction regression. Add ignored release benchmarks under existing raster_perf selector for 100/1000/5000 short G-Pen strokes (CPU paint + egui tessellation) and 64-point strokes (snapshot, append, actual undo/redo). Synthetic benchmarks exclude physical tablet input, real GPU upload/present, full commit side effects and other brush types; no latency claim before CI measurements. Next verify CI 138 and inspect measurements, then address initial snapshot cloning and actual full commit path, imported/marker/wet brush rendering and long-session QA. Timeline and UI/Animated Brush phases remain deferred until stabilization. No schema/protocol changes or merge/release.

## Freehand hot path and borrowed frame inspection (Commit 139)

Commit 138 full CI run 48206255578 (job 147970790421, build 609) passed 592 ordinary tests, 0 failed, 12 ignored; ten release performance tests, Clippy, Windows build, packaging and artifact upload passed. GPU probe SKIP. Dense redraw 100/1000/5000 strokes, first paint 2.395/5.438/19.644 ms and third pass 0.126/0.745/7.146 ms; third-pass tessellation 0.289/3.115/15.181 ms. Dense history first snapshot 0.159/0.956/5.617 ms; 5000-stroke snapshot across three passes 5.617–7.417 ms, undo 0.214–0.424 ms, redo 0.186–0.293 ms. Synthetic CPU measurements, not a before/after comparison against 137 or GUI/GPU FPS.

Remove unnecessary full frame clones from read-only selection bounds, media properties/hit testing, vector node inspection, onion-skin preview and live wet preview using existing layer_frame_view; true tweens still evaluate owned data. Empty selection bounds return immediately. Ordinary symmetry-off stroke transfers its existing allocation. Repeated brush commits on already credited frame/layer no longer write unchanged profile JSON or schedule redundant profile sync; first-credit saves and XP logic remain. Add freehand/undo/redo and held-frame bounds regressions, plus release raster_perf_dense_freehand_commit measuring actual begin/sample/finish methods for 100/1000/5000 authored 64-point strokes. Fixture precredits frame/layer and disables sound, smart shape and custom brushes to isolate common path; excludes UI event dispatch, real tablet and GPU, and initial profile credit I/O. Pre-edit full snapshot remains deliberately unchanged pending a safe exact sharing/delta design; don't claim that cloning was removed. No schema/protocol changes. CI 139 pending. Next verify CI and compare actual freehand times, investigate tessellation and safe structural sharing before further expansion. Owner manual release blockers remain open. No merge or release.
