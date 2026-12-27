# H08 native cut delivery

Compares three deliveries of the same cuts-only edit from one retained,
silent, software H.264 capture:

- `released`: an unmodified release CLI renders the saved project's queue.
- `fresh`: this tree's ordinary export, in process.
- `copy`: this tree's `AvcIntermediate::export_bridged`, in process.

```
cargo build -p effectcraft-export --example cut_delivery
python3 -B bench/avc_native.py PATH/TO/cut_delivery PATH/TO/effectcraft-cli
```

Use `--scenes`, `--edits` and `--pairs` to split a long run. The dev profile
optimises the codec, render and export crates, so it only understates the
in-process arms against a release build. `--preset speed` applies to this
tree. A release without that setting ignores it and uses its only recipe.

`vs_released` subtracts the release's median launch and project load, which
the in-process arms do not pay. Creating the capture is never included.
Report `capture_s` with any ratio: a user without a retained capture gains
nothing, and one edit rarely repays the capture alone.

Every copied sample must be the donor's own packet at the edit's position
and decode to the donor's picture. Clocks, sample description, independent
seeks and the encoder's receipt must agree. Any mismatch stops the report.
Quality is luma PSNR against the donor pictures the edit selected.
`worst_redone_loss_db` is the release's score minus this tree's score over
re-encoded frames only, so a positive number is a loss.
