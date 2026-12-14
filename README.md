# Cloud TUI

A small Rust terminal UI for browsing a **synthetic** cloud inventory. This prototype is local and read-only: no API requests, credentials, or real customer data. The green UI ALIVE dot is a local heartbeat, not a Cloud API health check.

## Terminal preview

```text
 CLOUD TUI   MOCK DATA   Project: qa-sandbox [p]                                                     ● UI ALIVE

 1  VM │ 2  Bare Metal
┌ Inventory ───────────────────────────────────────────────────┐┌ Selection ───────────────────────────────────┐
│  NAME                                   REGION  STATUS       ││demo-vm-01                                    │
│› demo-vm-01                             FRA     ACTIVE       ││                                              │
│  demo-vm-02                             LUX     BUILD        ││Region  FRA                                   │
│  demo-vm-03                             FRA     ERROR        ││Status  ACTIVE                                │
│  demo-vm-04                             WAW     SHUTOFF      ││IP      192.0.2.11                            │
│                                                              ││                                              │
│                                                              ││Resource ID                                   │
│                                                              ││00000000…0001                                 │
│                                                              ││                                              │
│                                                              ││Enter shows the full ID                       │
│                                                              ││                                              │

 / Filter:    ·   4 shown
 ↑↓ Select   Enter Details   y Copy ID   p Project   r Refresh   q Quit
```

```sh
cargo run --locked
```

Use an interactive terminal. At 84 columns or wider, the inventory and selection appear side by side; on narrower terminals, Enter opens the details in place.

| Key | Action |
| --- | --- |
| `1`, `2` or Tab | Switch between VM and Bare Metal |
| `p` | Open the project picker; ↑/↓ to move, Enter to switch, Esc to cancel |
| ↑/↓ or `j`/`k` | Move the selection |
| `/` | Search by name, region, state, ID, or IP |
| Enter / Esc in search | Apply / clear search |
| Enter / Esc | Open details / close details (or clear the filter) |
| `y` | Copy the full selected ID |
| `r` | Refresh demo display (no network) |
| `q` / Ctrl-C | Quit |

The picker starts on the current project. Switching clears the old resource filter and keeps the active VM or Bare Metal tab.

Clipboard uses `pbcopy` on macOS and `wl-copy` or `xclip` on Linux. If unavailable, open Details to view the full ID. The example IP addresses are from documentation ranges.

```sh
cargo test --locked
```

### Run without installing Rust on your Mac

With Podman running, from the repository directory:

```sh
podman run --rm -it -v "$PWD:/work:ro" -w /work \
  -e CARGO_TARGET_DIR=/tmp/cloud-tui-target docker.io/library/rust:1 \
  cargo run --locked
```

The container needs network access to download build dependencies. The demo itself makes no network requests. A Linux container does not share the Mac clipboard; open Details to see the full ID.
