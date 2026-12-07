# opcp-rs

The reference implementation in Rust of the [Open Program Communication Protocol (OPCP)](https://github.com/open-program-communication-protocol/opcp): a protocol for programs to find each other and send each other content, local first and extensible to other devices, with no daemon, on any system.

> [!WARNING]
> Work in progress. It follows the drafts of the specification and changes with them. The desktop profile is implemented on Linux only. Anything may change.

## What it is
- A library that implements the desktop profile (Linux, macOS, Windows) with its base binding, HTTP over Unix socket.
- `opcp`, a command line built on that library: `opcp listen PROGRAM` publishes an instance and prints what it receives, optionally with targets and a part that it launches with `OPCP_PARENT`; `opcp send PROGRAM[/INSTANCE[.KEY]] ITEM...` delivers content, to a target with `--target`, launching the program when it is not running and, with `--save`, saving content that is not in a file to the download directory to launch a program that has not adopted OPCP; `opcp programs ITEM...` lists the programs, and with `--targets` the targets, that may be offered for some content, for a «Send to» menu; `opcp targets` lists the targets of an instance; `opcp instances PROGRAM` lists the live instances; and `opcp parent` prints the instance that `OPCP_PARENT` names.

## Conformance
- Profiles: Desktop.
- Platforms: Linux only, of those of the Desktop profile.
- Optional bindings: none. It implements only the base binding of the Desktop profile, HTTP over Unix socket.

## Crates
- `opcp-core`: the core of the protocol: content, manifest, targets, media type matching, operations (`deliver`, `targets`), errors, versioning, resolution and activation, saving content to a file, offering receivers, and ports. Pure: no I/O.
- `opcp-http-unix`: the HTTP over Unix socket binding: client, server, wire JSON, `multipart` and handles over `SCM_RIGHTS`.
- `opcp-desktop`: the desktop profile: the base binding together with the adapters of each system. On Linux: the OPCP directory, instances and unlisted endpoints, `OPCP_PARENT`, identity (`SO_PEERCRED`, `SO_PEERPIDFD`, Flatpak), manifests, launching through desktop entries and D-Bus activation, saving content to the download directory, enumerating programs and offering receivers, and the shared-mime-info type hierarchy and glob patterns.
- `opcp-cli`: the `opcp` binary.

## Examples
[`examples/`](examples/README.md) has a «Send to» service menu for Dolphin, a script that sends the clipboard, and a manifest to try a program that has adopted OPCP with `opcp listen`.

## Build
Requires Rust 1.85 or later.

```sh
cargo build --release
cargo test
```

## License
Licensed under the [Apache License, Version 2.0](LICENSE).
