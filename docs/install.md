# Installing

Prebuilt binaries for Linux, macOS and Windows are on the
[releases page](https://github.com/jhtrace/buildwhy/releases). The Linux ones
are static (musl), so they run on any distribution without installing
anything else. On x86_64 Linux:

```sh
curl -LO https://github.com/jhtrace/buildwhy/releases/latest/download/buildwhy-x86_64-unknown-linux-musl.tar.gz
tar xzf buildwhy-x86_64-unknown-linux-musl.tar.gz
mkdir -p ~/.local/bin && install -m 755 buildwhy-x86_64-unknown-linux-musl/buildwhy ~/.local/bin/
```

For ARM Linux use `aarch64-unknown-linux-musl`, for macOS
`aarch64-apple-darwin` or `x86_64-apple-darwin`, and for Windows the
`x86_64-pc-windows-msvc` zip. `SHA256SUMS` on the same page has the
checksums (`sha256sum -c SHA256SUMS --ignore-missing`). Releases from v0.1.1
on also come with a build attestation, so you can check that a file was
built by this repository's release workflow:

```sh
gh attestation verify buildwhy-x86_64-unknown-linux-musl.tar.gz --repo jhtrace/buildwhy
```

To build it yourself you need Rust 1.88 or newer:

```sh
cargo install --locked --git https://github.com/jhtrace/buildwhy
```

For Ninja builds, `ninja` has to be on your `PATH`.

## Supported platforms

| | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Prebuilt binary | x86_64, aarch64 (static) | Apple silicon, Intel | x86_64 |
| Tested in CI | yes | yes | no |
| `why`, `time`, `headers`, `full`, `measure`, `html` | yes | yes | untested |
| `includes` | yes | yes | untested |
| `duplicates` | yes | no (needs ELF objects) | no |

- Build systems: CMake with Ninja or Unix Makefiles, with or without
  `CMakePresets.json`.
- Compilers: GCC and clang. MSVC is not supported.
- Ninja builds need `ninja` on the `PATH`; `duplicates` needs `nm`; the
  blame columns need `git`.
