# Frozen JPEG/PNG consumer graph

The dependency recipe for zencodec's checked JPEG/PNG guide (the site's
`checked_registry`, `checked_default`, `checked_web`, `checked_file` and
`checked_async` examples). `src/guide.rs` is the guide, copied from
zencodec `docs/examples/checked_operations.rs` at the pinned revision and
updated to use `Lcms`.

```sh
cargo test --locked
cargo tree --locked -i zencodec   # exactly one zencodec
```

Inside this repository, `zencodecs` resolves by relative path (`../../zencodecs`)
so the consumer always exercises the current workspace CMS (`lcms`) and codecs.
Outside this repository, replace that path with a pinned `imazen/zenpipe` git
revision and keep the `[patch.crates-io]` block: patches apply only from the
top-level workspace, so an external consumer of `zencodecs` repeats them.
