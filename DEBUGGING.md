# Debugging HifiMule

Commands to build and start everything are in the [Development Guide](docs/development-guide.md). To leave
your own data alone, set `HIFIMULE_APP_DATA_DIR` to an absolute temporary folder in every terminal.

## Daemon

```bash
npm run build:daemon -- run -p hifimule-daemon
```

Always go through `npm run build:daemon`: it prepares the audio libraries a plain `cargo run` would not find.
Messages appear in the terminal. For the path of a crash, set `RUST_BACKTRACE=1`.

To use a debugger, build with `npm run build:daemon -- build -p hifimule-daemon`, then attach it to the
running `target/debug/hifimule-daemon`.

Installed versions write `daemon.log` in the [data folder](docs/development-guide.md#configuration-files).

## Interface

```bash
cargo run -p hifimule-cpui
```

It needs a running daemon, or `hifimule-daemon` beside it in `target/debug`. To look at a screen without
servers or devices, use the [made-up library](docs/development-guide.md#with-a-made-up-library). Its log is
`ui.log`, on Windows and macOS.

Rust tests can drive any screen without a window, which is often the quickest way to reproduce a fault:
see [Test the interface](docs/development-guide.md#test-the-interface).

## Calling the daemon by hand

The daemon listens on a port of its own choice and wants a token. Both are in `runtime/owner.json` in the
data folder. Treat the token as a secret.

```bash
curl -X POST http://127.0.0.1:<port>/ -H "Authorization: Bearer <token>" -H "Content-Type: application/json" -d '{"jsonrpc":"2.0","method":"daemon.health","params":{},"id":1}'
```

The methods are in [API Contracts](docs/api-contracts-hifimule-daemon.md).
