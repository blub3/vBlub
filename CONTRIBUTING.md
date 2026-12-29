# Contributing

## Where knowledge may come from

vBlub is Apache-2.0. Copying or translating GPL code into it is not allowed.

- **Use freely:** processor and hardware manuals, published specifications, test results from real hardware, and what
  a guest system does when it runs.
- **Code under MIT, BSD or Apache-2.0** (for example Mesa's r300 driver): may be used if its notice is kept. Check the
  licence of each file.
- **GPL projects** (Ptolemy, QEMU, DingusPPC, SheepShaver and others): general ideas and published documentation only.
  Do not copy, translate or paraphrase their source.
- **Apple's Darwin source** (APSL): read it to learn what the kernel expects from hardware; do not copy it.

Name the document and section in a comment where hardware behaviour is not obvious.

**Looking at machine code.** Watch first what a system does. Take code of others apart only if nothing else shows how vBlub can work with
it, only from a copy that you may use, and only the parts you need. Note the question and the answer in your own words. Publish no
listings. Never use leaked source, internal papers or cracked programs.

**AI assistants** are allowed. Give them only the sources allowed here, check what they write, and say in the commit that one helped.

## Never commit

Mac OS, Apple ROMs, ATI or 3dfx drivers, disc images, or firmware binaries.

## Before a commit

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`unsafe` is denied by default. A crate that needs it opts out, and every block states why it is sound.

## Tools

Two examples of the crate `vblub-machine` help to find faults; the head of each file explains it.

- `trace` runs a guest without a window and shows its messages, screenshots and where it is.
- `lockstep` runs the interpreter and the translator side by side and stops at the first difference.
