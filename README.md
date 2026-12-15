# Cloud TUI

A small read-only terminal UI for Gcore Cloud. It starts with **synthetic** data and no network requests. Opt in to live lists with `--live`. The blinking `TUI` dot shows local UI activity. The separate `API` dot is gray
in the offline demo, yellow while requests are pending, green when the current
load or refresh completes with all HTTP 200 responses, and red on an error.
Red takes priority over pending. No extra health-check requests are sent.

## Terminal preview

```text
 G  CLOUD TUI  MOCK DATA   Project: qa-sandbox [p]                                                     ●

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
| `r` | Refresh resource lists (offline in demo) |
| `P` | Refresh the project list (live only) |
| `q` / Ctrl-C | Quit |

The header displays the selected project name and ID; in live mode it also displays the selected project’s client ID when the API provides it. The picker starts on the current project. Switching clears the old resource filter and keeps the active VM or Bare Metal tab.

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


## Live read-only lists

Live mode requires an explicit HTTPS API base URL and Gcore API key. Use the
appropriate trusted endpoint and a read-only credential. To test against a
non-production endpoint, set its URL locally; no environment-specific URLs or
credentials belong in this repository.

Build before exposing a credential to the process (Cargo can run dependency
build scripts):

```sh
cargo build --locked
# Populate GCLOUD_API_KEY securely in the environment before running:
GCLOUD_API_URL=https://api.gcore.com/cloud ./target/debug/cloud-tui --live
```

Configuration precedence:

- URL: `--base-url` → `GCLOUD_API_URL` → `base_url` in `--config`.
  Use the HTTPS origin or the Cloud base path ending in `/cloud` (with or without
  a trailing slash). Do not include `/v1` or a resource path.
- Key: `--api-key` → `GCLOUD_API_KEY` → `api_key` in `--config`. Prefer the
  environment or a private file: arguments can be visible in process lists or
  shell history.

- Automatic polling: `poll_interval_secs` in `--config` (default `5`; use
  `0` to disable). For example, use `{"poll_interval_secs": 10}` with the URL
  and key supplied through the environment.

An explicit JSON file may contain `base_url`, `api_key`, and `poll_interval_secs`. Keep it outside the
checkout, with permissions `0600`, and pass `--config /path/to/cloud-tui.json`.
Do not paste, log, or commit real credentials.

```sh
# Build without credentials; pass the key by environment variable name at runtime.
podman build -t cloud-tui:local .
podman run --rm -it -e GCLOUD_API_KEY -e GCLOUD_API_URL cloud-tui:local --live
```

The app sends only GET requests to the documented lists for
[projects](https://docs.gcore.com/api-reference/cloud/projects/list-projects),
[instances](https://docs.gcore.com/api-reference/cloud/instances/list-instances),
and [bare metal](https://docs.gcore.com/api-reference/cloud/bare-metal/list-bare-metal-servers), plus the [region directory](https://docs.gcore.com/api-reference/cloud/regions/list-regions).
The VM and Bare Metal tabs load independently across all regions for the project;
the region columns show the API region ID and its Keystone name from the region directory. Inventory shows creation time after status; on narrow terminals the extra columns stay available in Details. Missing metadata does not block inventory loading. Errors show the HTTP status and request ID
when available. Blank or unavailable fields are shown as a dash. The client does
not follow HTTP redirects, and does not fall back to demo data in live mode.

Press `t` to cycle the theme for the current session: Terminal (default),
[Nord](https://www.nordtheme.com/docs/colors-and-palettes/), and
[Dracula](https://draculatheme.com/contribute). HTTP status and API light colors
retain their meaning across all themes.

Press `l` (Logs, next to Refresh) to toggle the HTTP panel above the filter.
It shows completed requests, newest first: UTC time (HH:MM:SS), method and
colored status (or network error), request URI starting at `cloud/`, duration,
and request ID. The API origin appears next to the header indicators.
Logs stay in memory; no header values
other than validated request IDs, credentials, or response bodies are shown.

Select a resource and press **Enter** to load its detailed card in live mode.
Press Enter again to refresh, Page Up/Down to scroll, or Esc to return to the
summary. A refresh keeps the last successful details if the request fails.
The UI starts at most one detail batch per second across both tabs and silently
drops duplicate presses while the selected resource's batch is in flight.
VM details show each attached volume's ID, size, type, and boot/data role.
One filtered volume list enriches the IDs reported by the VM (with paging
if needed). The image name comes from the boot volume's metadata or an
image lookup if only the ID is available. VM and Bare Metal details group IPs and floating IPs by network, alongside
the network name, network ID, and subnet IDs.
The selection pane shows customer tags in a separate `TAGS` section for both VM
and Bare Metal, one tag per line, using the existing inventory response. Use
PgUp/PgDn to scroll the preview when needed.
Missing optional metadata leaves IDs visible. Names already present in the
details response do not require extra requests.
Live polling sends at most one background request per interval and targets
only the selected project and tab. With an open details card it alternates
between the inventory and the selected resource. Large lists use one page
per inventory tick; the old list stays visible until the new one is complete.
Polling the resource updates core details and reuses related metadata by ID;
press Enter for a full metadata refresh. If the resource disappears from the
list or the details API returns 404, the app closes the card and returns to the list.
The API is read-only; resource payloads and credentials are not logged.
