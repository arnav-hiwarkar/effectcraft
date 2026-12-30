# Requirements — render engine factory restart 2026-12-30
Fork arnav-hiwarkar/effectcraft 10wh/all, storytold untouched, CI off, quality gate binding. Tick only with evidence (head/test/measurement), never lane count.
- [ ] Finish #245 byte-identical / #252 real CLI repeat / #256 paired export (#243 strict-HW admission + #253 preview-cancel flag-off merged 2026-12-30 head 625bd4fe46; physical HW/UI proof still HOLD)
- [ ] Integrated verify: whole workspace check + real export path counters
- [x] Checker fix merged #267 head 4775587 (#267) — offline verdict fails forged/missing/collapsed
- [ ] GOP-lane budget fix (#268) measured, not just modelled
- [ ] HW encode line: Auto/Hardware/Software choice, forced never overridden, calibration receipts, probe/denylist
- [ ] HW decode line: seek/decode pool, zero-copy where proven, fallback receipts
- [ ] GPU rendering line: residency/ROI/culling, no readback storms, CPU parity, physical GPU gate
- [ ] Integration/worker line: export worker process design+slice, foreground progress during export
- [ ] Precompute/repeat line: idle eligibility, identity shadow, sealed track, wrong-frame = fail
- [ ] Proof line: baseline v0.27.1 vs fork, counters, kill criteria, flag-off inventory (26, none enable without proof)
- [ ] Held #177/#178/#183 only with identity/calibration proof
- [ ] 5x cold / full GPU / best HW: modelled until measured on real hardware (Mac/AnayPC owner Arnav/Fred)
- [ ] Licences/helpers owner Arnav, flag don't stall

Update 2026-12-30 ~14:05 IST: head 625bd4fe46; merged #243/#253/#287/#297-301/#305 GO-reviewed flag-off/diagnostics/test/instrumentation only. 5x/full-GPU/best-HW still modelled, Mac/AnayPC proof pending. Deadline Dec31 11:28 IST.
Update 2026-12-30 ~15:58 IST: head 7e5edec033; merged #256/#277/#288/#304/#306 GO-reviewed flag-off/harness/CPU-scope. #268 measured regression (reject promotion this regime), #289 cleanup HOLD, integrated check incomplete. 5x/full-GPU/best-HW still modelled, Mac/AnayPC pending.
Update 2026-12-30 ~16:57 IST: head 6fd858fa81; merged #286/#289/#302/#303/#307/#308 independent-GO flag-off/opt-in/diagnostics only. #268 duplicate-decode measured (flag off), #245/#284 cargo proof + integrated check still HOLD (quota/toolchain/reboot). 5x/full-GPU/best-HW modelled, Mac/AnayPC pending. Deadline Dec31 11:28 IST.
Update 2026-12-30 ~18:04 IST: head aa57ea77eb; merged #268/#309/#310/#312/#313 independent-GO flag-off/opt-in/diagnostics only; integrated workspace check PASS at 6fd858fa81. #245/#284/#311/#314 cargo proof HOLD (serialized cargo queue bottleneck). 5x/full-GPU/best-HW modelled, Mac/AnayPC pending. Deadline Dec31 11:28 IST.
Update 2026-12-30 ~21:25 IST: head 750bfd576b; merged #311/#318/#319/#320/#321/#322/#323 independent-GO flag-off/opt-in/diagnostics/test only after watchdog w7 restart. #314 HOLD conflict vs #318 (owner factory/w4-gpu), integrated check HOLD cargo queue, GOP larger-output measured slower byte-identical (keep off). 5x/full-GPU/best-HW modelled, Mac/AnayPC pending. Deadline Dec31 11:28 IST.
