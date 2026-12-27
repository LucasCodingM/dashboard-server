# Dashboard Server

A lightweight, self-hosted dashboard written in Rust to monitor server statistics, manage services, and handle downloads. Built with [Axum](https://github.com/tokio-rs/axum), [Askama](https://github.com/djc/askama), and [HTMX](https://htmx.org/).

## Features

- **Overview**: CPU load per core, memory, network throughput, temperatures, storage, containers and services on one page.
- **Detail tabs**: processes, file systems, network interfaces and Docker containers, with sortable columns.
- **History**: 1 h, 24 h, 7 d or 30 d. Kept in memory: it restarts empty with the server.
- **Power Consumption**: Estimated from Intel RAPL (Running Average Power Limit).
- **Services**: Start/stop Custom Web, Declin Discord (and its trading mode), Samba and MiniDLNA.
- **Download Manager**: `yt-dlp` for YouTube and m3u8 URLs, `wget` for other files, several URLs at once.
- **File Explorer**: browse, search, preview, edit text, upload (drag and drop, folders), download (folders as zip), copy, move, rename. Deleted items go to a trash folder (`.corbeille`, one per file system) until purged. Login required.
- **System Control**: Remote shutdown and reboot.
- **Authentication**: One password (`ADMIN_PASSWORD`), random session tokens valid for 7 days. Restarting the server logs everyone out.

## Prerequisites

- **Rust**: Stable toolchain.
- **OS**: Linux (relies on `systemd`, `/sys` filesystem, and standard Linux commands).
- **External Tools**:
  - `yt-dlp`: For video downloading.
  - `wget`: For file downloading.
  - `zip`: For downloading folders.
- **Permissions**: The user running the application requires `sudo` privileges for specific commands.

## Configuration

### Environment Variables

Create a `.env` file in the project root to configure download destinations:

```env
ADMIN_PASSWORD=choose-a-long-password
MOVIE_PATH=/stockage/videos/films
VIDEO_PATH=/stockage/videos
DOWNLOAD_PATH=/stockage/telechargements
# Root of the file explorer
BROWSE_ROOT=/stockage
# Read-only folders in the explorer, relative to BROWSE_ROOT (default shown)
PROTECTED_PATHS=databases,immich_library
```

### Sudoers Setup

Only needed when running outside Docker. Since the application executes system commands (`systemctl`), you should configure `sudo` to allow these without a password for the user running the dashboard.

Add the following to your `/etc/sudoers` (using `visudo`):

```bash
# Replace 'your_user' with the user running the dashboard
your_user ALL=(ALL) NOPASSWD: /usr/bin/systemctl start *, /usr/bin/systemctl stop *, /usr/bin/systemctl poweroff, /usr/bin/systemctl reboot
```

*Note: Reading RAPL power stats usually requires root privileges or specific read permissions on `/sys/class/powercap/intel-rapl/intel-rapl:0/energy_uj`.*

## Installation & Development

1. **Clone the repository**:
   ```bash
   git clone <repository-url>
   cd dashboard-server
   ```

2. **Build and Run**:
   ```bash
   cargo run --release
   ```
   The server will start at `http://localhost:3000`.

## Deployment

The dashboard runs with Docker Compose. `deploy.sh` pulls `main` on the server and builds the image there, so the architecture of the machine you deploy from does not matter.

```bash
git push
./deploy.sh
```

It connects to the `server` SSH alias and uses `/home/lucas/app/dashboard-server`. Override them with the `SERVER` and `DEST` environment variables. The `.env` file stays on the server.

### Restricting access

The dashboard listens on every interface. On the server, port 3000 is limited by a dedicated nftables table: `firewall/dashboard.nft` lists the allowed WireGuard addresses, and `firewall/dashboard-firewall.service` loads it at boot. They are installed as `/etc/dashboard-firewall.nft` and `/etc/systemd/system/dashboard-firewall.service`. `deploy.sh` does not update them.
