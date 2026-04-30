# sget

A small command line tool for downloading [Sia](https://sia.storage) share links.
Think `curl` for `sia://` URLs.

## Install

From [crates.io](https://crates.io/crates/sget):

```sh
cargo install sget
```

From source (this repo):

```sh
cargo install --path .
```

Either route produces a `sget` binary on your `PATH`.

## Usage

### Authorize once

```sh
sget login
```

`login` prints an approval URL — open it in a browser, approve the app, then
paste your recovery phrase at the prompt. The resulting app key is bound to
the indexer URL and stored under a *profile* (see [Profiles](#profiles)
below). By default everything goes under the `default` profile, talking to
`https://sia.storage`.

The key file is `chmod 600` on Unix. Treat it like an SSH private key: anyone
with it can read your stored data.

If you don't already have a recovery phrase, generate one as part of login:

```sh
sget login --new
```

### Download a share link

```sh
# Write to a file
sget download -o photo.jpg "sia://sia.storage/objects/abc.../shared?...#encryption_key=..."

# Pipe to stdout (the default)
sget download "sia://..." > photo.jpg
sget download "sia://..." | tar -xz
```

A progress bar is drawn on stderr when stderr is a TTY, so piping stdout to a
file or another process works without garbling output.

### Inspect a share link

```sh
sget check "sia://..."
```

`check` streams the object, computes a SHA-256, captures the first 512 bytes
for magic-byte type detection, and prints a structured report to stdout:

```
Object
  ID:        ...
  Size:      12345 (12.06 KiB)
  Encoded:   37200 (36.33 KiB)
  Slabs:     2

Slabs
  #0    10-of-30  6144 (6.00 KiB)
  #1    10-of-30  6201 (6.06 KiB)

Hosts (24 unique)
  3 sectors  ed25519:abc...
  ...

Content
  Length:    12345 (12.06 KiB)
  SHA-256:   ...
  Type:      image/png (png)
```

## Profiles

App keys are not transferable between indexers — a key authorized against
indexer A is meaningless to indexer B. `sget` handles that by storing each
app key under a named *profile* that records the indexer it was authorized
against. The default profile is named `default`.

```sh
# Log in to a different indexer under a separate profile
sget --profile work login --indexer https://my-indexer.example.com

# Use it for subsequent commands
sget --profile work download "sia://..."
sget --profile work check    "sia://..."

# List configured profiles
sget profiles
```

`--profile` is a global flag (works on every subcommand). `--indexer` lives
on `login` only — once a profile is created, the indexer is read from disk
and doesn't need to be repeated.

Profile names may contain ASCII letters, digits, `-`, `_`, and `.`.

### Storage layout

All profiles live in a single `config.toml` file:

| OS      | Path                                                              |
| ------- | ----------------------------------------------------------------- |
| macOS   | `~/Library/Application Support/tech.Sia.sget/config.toml`         |
| Linux   | `~/.config/sget/config.toml`                                      |
| Windows | `%APPDATA%\Sia\sget\config\config.toml`                           |

Format:

```toml
[profiles.default]
indexer = "https://sia.storage"
app_key = "<64 hex chars>"

[profiles.work]
indexer = "https://my-indexer.example.com"
app_key = "<64 hex chars>"
```

The file is `chmod 600` on Unix and is rewritten atomically (write-to-tmp +
rename) on every `login`. Treat it like an SSH private key — anyone with it
can read your stored data on the listed indexers.

To delete a profile, edit the file and remove its `[profiles.<name>]` block.

## Logging

Set `RUST_LOG` to surface internal SDK logs:

```sh
RUST_LOG=info sget download "sia://..."
RUST_LOG=sia_storage=debug sget check "sia://..."
```

## Account readiness

Right after `login`, the indexer needs a moment to propagate the registration
on the network. `download` and `check` will fail fast with a clear message
until the account is ready — wait a bit and retry.

## License

MIT — see [LICENSE](LICENSE).
