29 Desember 2026 — v0.1.33 — Stable Inventory Row Hover Actions (`opsterm-egui`):
- **Perbaikan glitch hover tombol Edit di daftar Inventory** ([`egui/src/device_list.rs`](egui/src/device_list.rs)): status hover baris device kini memakai geometri pointer (`ui.rect_contains_pointer`) alih-alih `response.hovered()`, sehingga tombol inline Edit/Favorit tidak lagi mencuri hover baris dan badge protokol (`SSH`) tidak berkedip bergantian dengan `Edit` saat kursor diam di area aksi; ditambah regression test `edit_button_stays_clickable_while_hovered`. 254 test `opsterm-egui` lulus. [Catatan rilis](docs/releases/v0.1.33.md).

18 Desember 2026 — v0.1.32 — Pointer Hover Cursor Fix (`opsterm-egui`):
- **Kursor `PointingHand` global & perbaikan overlay terminal** ([`egui/src/ui_kit.rs`](egui/src/ui_kit.rs), [`egui/src/main.rs`](egui/src/main.rs), [`egui/src/device_list.rs`](egui/src/device_list.rs)): menyetel `visuals.interact_cursor = Some(CursorIcon::PointingHand)` agar seluruh tombol standar, checkbox, menu, status pill, Find Bar, dan Toast menampilkan kursor klikable (bukan I-beam `Text`); menunda `ctx.set_cursor_icon(CursorIcon::Text)` hingga setelah overlay melayang (`OFFLINE Session ended`, `HOST KEY`, `PACED PASTE`, dan pill `Live +N`) dicek dengan `pointer_over_overlay`; serta menambahkan `.on_hover_cursor(PointingHand)` pada widget klikable custom (baris device & bintang favorit, baris Command Palette, judul header split pane, tab pill, dan tombol `×` tab). 253 test `opsterm-egui` lulus. [Catatan rilis](docs/releases/v0.1.32.md).

18 Desember 2026 — v0.1.31 — Multi-Vendor SP/NOC Troubleshooting Suite & Smart Log Analyzer (`opsterm-egui`):
- **Universal Multi-Vendor Intent Translator (`Ctrl+K`) & Smart Right-Click Pivot** ([`egui/src/sp_intel.rs`](egui/src/sp_intel.rs), [`egui/src/command_palette.rs`](egui/src/command_palette.rs), [`egui/src/button_bar.rs`](egui/src/button_bar.rs)): 50+ intent diagnostik *read-only* (**BGP, BFD, OSPF, IS-IS, MPLS LDP/RSVP, Segment Routing SR-MPLS/SRv6, L2VPN VPWS/VPLS/EVPN, L3VPN VRF/VPNv4, Interface/Optics, System/Logs**) otomatis diterjemahkan untuk **IP Infusion OcNOS**, **Juniper Junos**, **Cisco IOS-XR**, **Cisco IOS/IOS-XE**, **Huawei VRP**, **MikroTik RouterOS v7**, dan **Arista EOS** (termasuk deteksi vendor & preset pager `ocnos`/`arista` dan override vendor di dalam modal `Ctrl+K`), ditambah submenu klik-kanan **SP Pivot** untuk token IP/Prefix, Interface, MPLS Label/SID, RD:RT, dan VC-ID.
- **One-Click SP Triage Pack & Cross-Vendor PE-A vs PE-B E2E (`Ctrl+Shift+N`)** ([`egui/src/noc_triage.rs`](egui/src/noc_triage.rs)): playbook siap pakai (*BGP Peer Down/Flap*, *IGP & BFD*, *MPLS/SR*, *L2VPN E2E*, *L3VPN E2E*) paralel pada 1–2 router lintas vendor (menggunakan ulang `build_ssh_exec_argv` + `askpass`), highlight mismatch/anomali (MTU mismatch, `VC-Dn`, `ExStart`, `Idle`, `no label`), serta ekspor tiket Markdown 1-klik.
- **Batch Audit "Run by SP Intent", SP Smart Highlighting & SP Calculators** ([`egui/src/batch_audit.rs`](egui/src/batch_audit.rs), [`egui/src/cli_intel.rs`](egui/src/cli_intel.rs), [`egui/src/net_tools.rs`](egui/src/net_tools.rs)): audit paralel per-intent untuk folder campuran multi-vendor dengan pengurutan otomatis baris `FAILED`/anomali ke atas; perluasan highlight & alert trigger SP (termasuk interface OcNOS `ce`/`xe`/`po`, XR `FH`/`Hu`/`BE`, Huawei `100GE`/`Eth-Trunk`, Juniper L2circuit flags, RD:RT, IS-IS NET); serta 3 tab baru di Network Toolbox (**SRGB/SID**, **Decoder** Juniper/BGP Notification/4-byte ASN, dan **MTU** overhead calculator).
- **Smart Log Analyzer / Syslog Demystifier** ([`egui/src/log_analyzer.rs`](egui/src/log_analyzer.rs), [`egui/src/main.rs`](egui/src/main.rs)): upgrade *Session Logs* dengan 3 sumber (*Saved Files*, *Active Tab*, *Paste Syslog*), filter severity pills (`ALL`/`ERR`/`WARN`/`PROTO`/`INFO` + *Problems only*), filter kategori protokol, *Include/Exclude* (teks/regex), deduplikasi flap berulang (*Collapse repeats* `×N`), ringkasan insiden otomatis (top affected IP/interface + penjelasan penyebab umum syslog SP), dan ekspor ringkasan Markdown. Seluruh fitur bersifat *on-demand* tanpa menambah tombol permanen di layar terminal. 332 test Rust (`79` core + `253` egui) lulus. [Catatan rilis](docs/releases/v0.1.31.md).

18 Desember 2026 — v0.1.30 — Quick Macro Bar Default OFF & UI Polish (`opsterm-egui`):
- **Quick Macro Button Bar OFF secara default + tombol `×`** ([`egui/src/button_bar.rs`](egui/src/button_bar.rs), [`egui/src/main.rs`](egui/src/main.rs)): menonaktifkan *Quick Macro Button Bar* secara default (termasuk saat upgrade dari `v0.1.28`/`v0.1.29` melalui key `show_macro_bar`) agar tampilan terminal tetap bersih, menambahkan tombol **`×`** dan **`+`** yang selalu terlihat di pojok kanan Macro Bar, serta menambahkan tombol **`×`** pada header *Command Composer*.
- **Anti-duplikasi bar & rapikan Status Bar**: menyembunyikan bar chip command atas (`Filter cmds…`) saat Macro Bar bawah sedang aktif, memperhalus padding/warna *vertically centered* tombol macro, serta meringkas badge alert merah dan pill `MACRO` pada lebar sempit agar `CMD` / `MACRO` tidak terpotong di tepi kanan. 323 test Rust (`79` core + `244` egui) lulus. [Catatan rilis](docs/releases/v0.1.30.md).

17 Desember 2026 — v0.1.29 — Stuck Mouse/Focus Escape Reporting Fix (`opsterm-egui` + `opsterm-core`):
- **Pengaman 3 Lapis Kebocoran Mouse/Focus Reporting (`^[[<35;...M` / `^[[I`)** ([`core/src/providers/mod.rs`](core/src/providers/mod.rs), [`egui/src/main.rs`](egui/src/main.rs)): mencegah kode escape SGR mouse (`1000`–`1006`) dan focus (`1004`) tercetak mentah ke terminal setelah aplikasi TUI (`opencode`, `codex`, `vim`, `htop`, `tmux`) keluar/crash tanpa mematikan mode tersebut — lewat cek `termios` PTY *cooked/echo* (`ICANON | ECHO`) dan prompt shell lokal idle, auto-reset saat keluar `ALT_SCREEN` (`1049l`), gate *hover/focus* agar gerakan mouse dari dialog melayang atau pane lain tidak bocor, serta *self-healing echo guard* untuk sesi SSH remote yang memantulkan `^[[<`/`^[[I`/`^[[O`.
- **Manual `Reset terminal modes`** ([`egui/src/command_palette.rs`](egui/src/command_palette.rs), [`egui/src/main.rs`](egui/src/main.rs)): tombol 1-klik di menu klik-kanan terminal dan Command Palette (`Ctrl+K`) untuk membersihkan mode mouse, focus, `ALT_SCREEN`, *bracketed paste*, cursor-key, dan SGR yang nyangkut tanpa mematikan proses yang sedang berjalan. 323 test Rust (`79` core + `244` egui) lulus. [Catatan rilis](docs/releases/v0.1.29.md).

17 Desember 2026 — v0.1.28 — Enterprise SSH/NOC Resilience & UI/UX Refinement (`opsterm-egui` + `opsterm-core`):
- **Seamless SSH Host-Key Verification & Legacy Router Crypto Auto-Fallback** ([`core/src/askpass.rs`](core/src/askpass.rs), [`core/src/host_trust.rs`](core/src/host_trust.rs), [`core/src/security/mod.rs`](core/src/security/mod.rs), [`egui/src/ssh_trust.rs`](egui/src/ssh_trust.rs)): menghilangkan kebutuhan `ssh` manual di terminal luar — modal verifikasi `SHA256:...` muncul otomatis saat proses PTY/SFTP mendeteksi host key baru atau berubah (mendukung Bastion `ProxyJump` & router legacy KEX via fallback OpenSSH probe), *one-shot cryptographic fingerprint approval* di `askpass`, bar inline 1-klik untuk prompt PTY interaktif, serta opsi **Legacy Router SSH Crypto** (`ssh-rsa`, SHA-1 KEX, CBC ciphers) lengkap dengan tombol 1-klik **Enable Legacy Crypto & Retry** saat negosiasi gagal (tanpa pernah melemahkan `StrictHostKeyChecking`).
- **Smart Auto-Reconnect, Scrollback Continuity & Paced Multi-Line Paste** ([`egui/src/session_stability.rs`](egui/src/session_stability.rs)): *exponential backoff* (`2s → 4s → 8s → 15s → 30s`) yang menolak loop pada kegagalan autentikasi/host-key, menjaga seluruh scrollback output & sesi audit log tetap utuh saat *reconnect* dengan pembatas ber-timestamp, keepalive `ServerAliveCountMax=3` + Telnet/Serial Anti-Idle NUL byte, serta **Paced Multi-Line Paste** (`Instant`, `Router Safe 18ms/ln`, `Serial/OLT 45ms/ln`) bebas escape `^[[200~` dengan tombol darurat `Stop (Esc)`.
- **Clean Plain-Text Audit Logging, Crash-Safe Session Restore, Context-Aware Macro Bar & Resilient Tunnels** ([`core/src/logging/mod.rs`](core/src/logging/mod.rs), [`core/src/tunnel/mod.rs`](core/src/tunnel/mod.rs), [`egui/src/button_bar.rs`](egui/src/button_bar.rs)): filter streaming pembersih ANSI/backspace/`--More--` dengan prefix `[YYYY-MM-DD HH:MM:SS]`, pemulihan snapshot sesi & layout terakhir 1-klik, **Quick Macro Button Bar** yang otomatis beradaptasi ke konteks vendor (`JUNOS`/`HUAWEI`/`IOS-XR`/`CISCO`/`ROUTEROS`/`LINUX`), 1-klik **Open SFTP** dari tab SSH aktif, serta **SSH Tunnels** dengan *local port health probe* (`LISTENING`) dan *auto-restart*.
- **UI/UX Overhaul** ([`egui/src/ui_kit.rs`](egui/src/ui_kit.rs), [`egui/src/main.rs`](egui/src/main.rs)): **Floating Top-Right `Ctrl+F` Find Bar** di mode Single/Split/Grid tanpa memicu resize PTY (`SIGWINCH`), unified tab pill dengan tombol `×` terintegrasi & vector status dot, 34px vector Activity Rail, NOC Diagnostic Error Card, timer offline terbeku akurat, unified dismissible Toast, dan standardisasi seluruh dialog. 322 test Rust (`79` core + `243` egui) & 29 test packaging lulus. [Catatan rilis](docs/releases/v0.1.28.md).

17 Desember 2026 — NOC & Flagship Terminal Suite (`opsterm-egui`):
- **Pre/Post Maintenance Snapshot Diff** ([`egui/src/noc_diff.rs`](egui/src/noc_diff.rs)): snapshot output command terakhir atau scrollback sebelum & sesudah maintenance (`Ctrl+Shift+D`), perbandingan *side-by-side* maupun *unified diff*, filter baris berubah, dan ekspor laporan Markdown/diff ke Clipboard atau Scratchpad.
- **Smart Network CLI Intelligence** ([`egui/src/cli_intel.rs`](egui/src/cli_intel.rs)): pewarnaan sintaks CLI jaringan otomatis tanpa konfigurasi (status BGP/OSPF/interface `Established`/`Up`/`Active`/`Down`, IPv4/CIDR, interface `xe-`/`et-`/`ge-`/`Gi`/`Eth-Trunk`, ASN), **Live Background Alert Triggers** (menyalakan badge merah `!` pada tab & status bar saat kata kunci kritis seperti `BGP_IO_ERROR` atau `COMMIT FAILED` muncul), **Command Block Jump & Copy Last Command Output** (`Ctrl+Shift+Up/Down`, `Ctrl+Shift+Y`), **Timestamp Gutter Toggle (`HH:MM:SS`)** di kiri terminal (`Ctrl+Shift+M`), serta **Keyboard Hint Picker (`Ctrl+Shift+O`)** dengan overlay kode huruf untuk Copy/Insert/Ping/Traceroute/SSH/Subnet Calc tanpa mouse.
- **Parallel Multi-Router Batch Audit** ([`egui/src/batch_audit.rs`](egui/src/batch_audit.rs)): eksekusi command paralel terbatas (*bounded worker pool*, `build_ssh_exec_argv` tervalidasi) lintas Folder, `#tag`, atau seluruh perangkat SSH dengan tabel matriks status/durasi/output live dan ekspor laporan Markdown & CSV.
- **SSH Host-Key Trust, `~/.ssh/config` Import & Bastion Picker** ([`core/src/host_trust.rs`](core/src/host_trust.rs), [`egui/src/ssh_trust.rs`](egui/src/ssh_trust.rs)): probe fingerprint SHA-256 server SSH dan manajemen `~/.ssh/known_hosts` secara eksplisit tanpa pernah melemahkan `StrictHostKeyChecking`, import satu-klik dari `~/.ssh/config`, serta dropdown **Pick Bastion** multi-hop di Device Editor.
- **SFTP Pro & NetBox Dynamic Inventory Sync** ([`egui/src/remote_files.rs`](egui/src/remote_files.rs), [`egui/src/netbox_sync.rs`](egui/src/netbox_sync.rs)): dukungan *drag-and-drop* file dari OS ke SFTP Browser, **Transfer Queue** ber-progress, **Quick Remote File Editor** (`<= 512 KiB`, `Ctrl+S` langsung upload atomik via direktori sementara `0700`), serta sinkronisasi inventori *read-only* dari NetBox API dengan token tersimpan eksklusif di OS Keyring/Vault dan dikirim lewat stdin `curl -K -` (tidak pernah di argv/env/SQLite).

16 Desember 2026 — UI/UX Compact Pro & Feature Expansion (`opsterm-egui`):
- Design System terstandarisasi ([`egui/src/ui_kit.rs`](egui/src/ui_kit.rs)): semantic color tokens lintas 5 tema (Opencode, Terax, Tokyo, Catppuccin, Nord), opsi UI Density (`Compact (Pro)` default & `Standard`), chrome tipis (menubar 34px, tabbar 32px, statusbar 26px, command bar 1 baris 34px, device row 38px), 2-column aligned form grids, badge/pill seragam, dan dialog footer konsisten.
- Sidebar & Inventory Pro: tab `All | ★ Fav | Recent`, filter protokol (`All`/`SSH`/`TEL`/`COM`), pin favorit, live-session indicator, Device Editor lengkap (ProxyJump, Identity file, Tags, Notes, Favorite), CSV Export, serta Restore encrypted backup (AES-256-GCM + Argon2id).
- Terminal & Workspace Pro: Universal Command Palette (`Ctrl+K`), Find Bar (`Ctrl+F`) dengan match counter, Prev/Next (`Shift+Enter`/`Enter`), Case-sensitive (`Aa`) & Regex (`.*`), Split Pane vertikal & horizontal dengan header pane + pemilih sesi + swap, serta interactive Status Bar pills (`CMD`, `LOG`, `HL`, `SPLIT`, `GRID`, `TUN`, `VAULT`).
- NOC Network Toolbox ([`egui/src/net_tools.rs`](egui/src/net_tools.rs)), Session Logs Viewer, dan SFTP Browser upgrade (Size/Permissions/Modified, inline Rename, Upload file, Copy path).
- Command Library & Automation Pro: `execute_mode` (`Send`/`Insert`), `risk_level` (`LOW`/`MED`/`HIGH`) dengan modal konfirmasi untuk high-risk, prompt variabel `{{var}}`, Composer command history (`Alt+↑/↓` + dropdown), serta progress step live pada Runbooks.
- Multi-Session & Flagship Terminal UX: **Live Keystroke Sync Input (`Ctrl+Shift+S`)** dengan warning banner & per-pane `B` toggle, **Folder Connect All** (termasuk langsung ke Grid), **Auto Grid 2×2 & 3×2 (hingga 6 pane)** + tombol Maximize pane (`⤢`), **Tab Color Accents** (otomatis dari tag `prod`/`staging`/`lab`/`core`/`edge` + menu klik-kanan), **Unseen Activity Dot** pada tab background, **Multi-Session Manager** dengan filter + bulk actions (`Reconnect offline`, `Close idle`, `Sync All/None`, traffic counter), **Rich Workspaces** (simpan layout + rasio split), **Smart Terminal Right-Click** (langsung Ping/Traceroute/TCP Probe/Subnet Calc dari IP yang diseleksi, Copy all scrollback, Save to Scratchpad/Command), **Multi-Line Paste Guard**, **Floating Scroll-to-Bottom Pill**, **Auto-Log Remote Sessions**, **Pro Activity Rail**, serta **Quick Launcher** pada empty state.
- Verifikasi: 211 test `opsterm-egui` lulus dan `cargo clippy --all-targets -- -D warnings` bersih.

20 November 2026 — v0.1.22: Command library untuk menambah/mengedit/menghapus command tersimpan, command bar dengan filter dan chip ringkas, find bar `Ctrl+F`, aturan highlight yang tersimpan, serta quick connect serial (`/dev/ttyUSB0 115200`) di palette `Ctrl+T`. 180 test egui lulus. [Catatan rilis](docs/releases/v0.1.22.md).

19 November 2026 — v0.1.21: device bisa dihapus lewat menu klik-kanan atau dialog Edit dengan konfirmasi; tab yang sedang terbuka tetap berjalan tetapi tidak lagi terhubung ke device tersimpan. 175 test egui lulus. [Catatan rilis](docs/releases/v0.1.21.md).

19 November 2026 — v0.1.20: palette koneksi `Ctrl+T` dengan pencarian nama/host/user/tag yang mengabaikan spasi dan tanda baca (`pe ktt` cocok dengan `PE-KTT-01`) serta quick connect `user@host`; folder baru langsung tampil tanpa device. 174 test egui lulus. [Catatan rilis](docs/releases/v0.1.20.md).

18 November 2026 — v0.1.19: build portabel macOS (aarch64/x86_64) dan Windows (x86_64) ditambahkan; Keychain/Credential Manager, updater Windows dengan rename-lalu-restart, dan manifest pembaruan tunggal. Build belum di-notarize/di-code-sign. [Catatan rilis](docs/releases/v0.1.19.md).

# Feature Status

9 November 2026 — v0.1.18: memperbaiki dialog GNOME “OpsTerm is not responding” di Wayland; vsync dimatikan agar eglSwapBuffers tidak memblokir thread UI saat jendela tersembunyi/tertutup. 171 test egui lulus. [Catatan rilis](docs/releases/v0.1.18.md).

3 November 2026 — v0.1.17: kontrol pemulihan sidebar dibuat minimalis tanpa tombol besar; jendela Runbooks menampilkan target/status, menjelaskan kegagalan, dan menyediakan Stop; Run menjalankan script pada sesi aktif. 170 test egui lulus. [Catatan rilis](docs/releases/v0.1.17.md).

3 November 2026 — v0.1.16: sidebar yang disembunyikan menampilkan rail dengan tombol pemulihan; header sidebar, menu bar, tab bar dan status bar dibuat responsif agar tombol tidak bertumpuk pada jendela sempit. 167 test egui lulus, termasuk render 360 px. [Catatan rilis](docs/releases/v0.1.16.md).

3 November 2026 — v0.1.15: sidebar devices bisa disembunyikan/di-collapse dan statusnya diingat; fallback font egui dipulihkan; shortcut editor seperti nano (Ctrl+O/W/K/U/G, Ctrl+/) dan Ctrl+V cepat sampai ke terminal; dukungan macOS menambahkan Cmd untuk shortcut aplikasi, Option sebagai Meta, serta Cmd+C/X/V/A dan Cmd+Backspace/Left/Right. 166 test egui lulus. [Catatan rilis](docs/releases/v0.1.15.md).

1 November 2026 — v0.1.12: export backup terenkripsi berisi devices, folder, command, workspace, runbook, settings dan kredensial opsional; payload memakai Argon2id + AES-256-GCM, file `0600`, dan path pribadi dibersihkan dari dokumentasi. [Test backup](core/src/backup.rs).

29 Oktober 2026 — v0.1.11: updater menyimpan lokasi executable saat startup, mengenali pembaruan terverifikasi yang sudah terpasang sebagai perlu restart, serta menolak perubahan target yang tidak dikenal dan installer bersamaan. [Bukti pengujian](docs/updater-replaced-executable-2026-10-29.md).

29 Oktober 2026 — v0.1.10: login Telnet mengenali prompt berwarna/terpotong dan spasi sebelum titik dua; pager Huawei menunggu kredensial serta prompt CLI, dengan batas urutan output untuk menghindari banner lama. Double-click dan credential tersimpan diuji pada koneksi loopback nyata. [Bukti pengujian](docs/telnet-startup-2026-10-29.md).

28 Oktober 2026 — v0.1.9: dialog konfirmasi tutup dirapikan dengan hierarki teks, panel nama sesi, ikon vektor, padding lebih lega dan tombol destruktif solid. Fokus awal Cancel serta kebijakan sesi aktif tetap dipertahankan.

28 Oktober 2026 — v0.1.8: arah auto-scroll seleksi diperbaiki dan diuji dengan drag/hold/copy ke scrollback. Pencatatan otomatis tanpa isi terminal ditambahkan untuk menelusuri freeze acak; penyebab freeze belum terkonfirmasi. [Bukti dan batasan](docs/scroll-selection-and-stalls-2026-10-28.md).

27 Oktober 2026 — v0.1.7: paket native/AppImage/arsip portabel untuk x86_64 dan ARM64 dengan baseline glibc 2.35; updater AppImage mengganti file luar bertanda tangan. Konfirmasi X hanya untuk koneksi aktif atau pekerjaan lokal terdeteksi, bukan tab idle/terputus. [Rincian pengujian](docs/linux-portability-2026-10-27.md).

27 Oktober 2026 — v0.1.5: kompatibilitas keyboard terminal (DECCKM/ncdu, F1–F12, modifier, bracketed paste, IME), mouse reporting/scroll opencode, truecolor + OSC/DA/DSR untuk tema Codex/opencode, dan render reverse-video. 117 test egui + 55 test core lulus. [Catatan rilis](docs/releases/v0.1.5.md).

27 Oktober 2026 — v0.1.4: command console Telnet GNS3 membuka satu jendela dengan nama node, tanpa local shell tambahan. Host/port/title divalidasi; roundtrip Telnet, dua jendela bersamaan, koneksi gagal dan konfirmasi close diuji. [Bukti pengujian](docs/gns3-console-2026-10-27.md).

27 Oktober 2026 — v0.1.3: paste clipboard gambar ke CLI agent dan konfirmasi X tab/aplikasi/restart. PNG diuji pada clipboard asli dan composer Codex. [Bukti pengujian](docs/image-paste-close-2026-10-27.md).


26 Oktober 2026 — v0.1.2: operasi transport egui dipindahkan ke worker dengan antrean terbatas; shutdown Telnet, retry resize, dan Ctrl+C native diuji. Importer pihak ketiga lama dihapus; CSV tetap tersedia. [Bukti pengujian](docs/responsiveness-2026-10-26.md).


## Repository layout (workspace)

- `core/` — `opsterm-core`: all UI-agnostic logic (domain, security/argv,
  providers, SQLite storage, logging, credentials, tunnels, SFTP). Shared.
- `src-tauri/` — the Tauri desktop app (web UI + IPC). Re-exports core.
- `native/` — `opsterm-native`: a GTK4 + VTE desktop app. **Binary ~1.5 MB**,
  its own window (not GNOME Terminal), reuses core for storage/security/argv.
  Build: `cargo build -p opsterm-native --release`.

Memory reality (measured): GTK4/VTE baseline ≈ 65 MB PSS (122 MB RSS) with no
tab open; the Tauri/WebKitGTK baseline is similar or higher. The egui client
(custom renderer, no toolkit UI) is the lightest at ≈ 50 MB PSS / 11 MB binary.
Idle tabs are cheap in every client.

## egui client (`opsterm-egui`) — custom-rendered, no toolkit/webview

**Public release v0.1.1:** source and signed Linux x86_64 assets are published on GitHub. Default HTTPS update checks, real old-to-new installation/rollback, CI and the release workflow are verified. [Evidence and next-release instructions](docs/github-release-2026-10-26.md).

Pilihan font monospace, empat palet teks, brightness dan preview kini tersedia di Settings. Penyimpanan, pergantian warna dan restart diuji melalui GUI asli. [Panduan dan verifikasi](docs/terminal-appearance-2026-10-26.md).

26 Oktober 2026: perbaikan hover X, scroll terminal per piksel dan kecepatan wheel 2×, serta pengurangan atlas font telah diuji. Hasil desktop: RSS idle 94,61 → 90,42 MiB; target 15–30 MiB RSS belum tercapai. [Laporan pengukuran dan verifikasi](docs/performance-2026-10-26.md).

| Area | Feature | Status |
|---|---|---|
| Transport | Local shell · SSH (OpenSSH + native russh) · Telnet (auto-login) · Serial | Implemented |
| Integration | GNS3 desktop custom Telnet console command (one window per launch) | Tested |
| Layout | Tabs (drag-reorder) · Split (drag-resize) · 2×2 grid monitor | Implemented |
| Devices | Editor (host/port/proto/user/credential/pager/backspace/login) · vendor profiles · import CSV · filter | Implemented |
| Commands | Library + button bar · broadcast to selected targets · runbooks (expect) · auto pager-disable & auto login/enable | Implemented |
| Output | Keyword highlight (editable rules) · find · logging per session (`0600`) · scratchpad · double-click copy · select-all · export output · encrypted backup export (optional credential secrets) | Implemented |
| Tools | SFTP browser · SSH tunnels (L/R/D) · subnet calculator · ping · traceroute · DNS | Implemented |
| Session | Workspace save/restore · auto-reconnect · bell + desktop notification | Implemented |
| Look | macOS-style menu bar · 4 UI themes · font family/weight + zoom · 4 text palettes · brightness + preview | Implemented |
| Tests | 147 egui tests + native GUI smoke (local PTY, tabs, composer, appearance, agent image paste, close confirmation, GNS3 Telnet) | Tested |


Legend: **Planned** · **In Progress** · **Implemented** (works, tests pass) ·
**Tested** (verified end-to-end on the target platform).

Last updated: 2026-10-16 (Phases 0–5 implemented through M3 feature set).

## Foundation, transports and terminal

| ID | Feature | Status | Evidence |
|---|---|---|---|
| — | Tauri v2 + React/TS/Vite scaffold | Implemented | `npm run build`, `cargo build` |
| — | Safe process spawn architecture (argv, no shell strings) | Implemented | `security::tests::*` |
| FR-01 | SSH engine (OpenSSH via PTY) | Tested | `tests/openssh_pty.rs`; host-key policy never weakened |
| FR-02 | Local shell / PTY | Tested | `tests/pty_shell.rs` |
| FR-03 | Terminal renderer (xterm, themes) | Implemented | `TerminalPane`, `theme.ts` |
| FR-03 | Clipboard: Ctrl+Shift+C/V, Ctrl+Insert/Shift+Insert, right-click menu, middle-click paste | Implemented | `TerminalPane`, e2e |
| FR-03 | Multi-line paste review modal (replaced `window.confirm`) | Implemented | `TerminalPane`, e2e |
| FR-03 | Backspace normalization per device/global (DEL 0x7F vs BS 0x08 for Huawei/Cisco) | Implemented | SessionEditor field + Settings; `TerminalPane` |
| FR-03 | Paste newline normalization to CR (+ optional paced line-by-line) | Implemented | `TerminalPane`; e2e with CR-only mock |
| FR-04 | Quick Connect | Tested | `quickConnect.test.ts`, e2e |
| FR-06 | Tabs / session lifecycle | Implemented | e2e isolation + close |
| FR-06 | Idle-tab hibernation (serialize + dispose; bounded buffer) | Implemented | `terminalRegistry` state cache, `TerminalPane` |
| FR-14 | Telnet client (IAC negotiation, insecure marker) | Implemented | `telnet.rs` tests; STATUS "INSECURE" |
| FR-14 | Telnet opt-in auto-login (username/password from inventory) | Implemented | `LoginAutomation` tests; prompt-tail match, single attempt |
| FR-15 | Serial console (termios, baud/parity/flow, break) | Implemented | `serial.rs` tests; `connection_serial_break` |
| FR-17 | SFTP/SCP (interactive `sftp` tab + `scp` jobs) | Implemented | `sftp_pty.rs`, `transfer/` tests |

## Persistence, settings, logging, search

| ID | Feature | Status | Evidence |
|---|---|---|---|
| FR-05 | Saved Session Manager (SQLite, WAL, migrations) | Implemented | `tests/storage.rs`, e2e |
| FR-05 | Nested folders + filter/search | Implemented | `SavedSessionsPanel` |
| FR-05 | Drag-and-drop move (sessions & folders) | Implemented | HTML5 DnD + cycle guard |
| FR-07 | Settings (general/terminal/SSH/appearance/logging) | Implemented | `SettingsPanel` persisted |
| FR-07 | Terminal color schemes (dark/light/solarized/green) | Implemented | `theme.ts` |
| FR-07 | UI light/dark/system chrome (`uiTheme`) | Implemented | `data-theme` + CSS remap; e2e light-theme |
| FR-08 | Find in terminal (Ctrl+F) | Implemented | `TerminalSearchBar` |
| FR-08 | Reusable highlight presets | Implemented | `highlight` store + `HighlightPanel` |
| FR-08 | Automatic on-output keyword decoration | Implemented | debounced, bottom-only, bounded regex |
| FR-09 | Logging / evidence capture (0600, rotation, index) | Implemented | `logging::tests` |
| — | Recent connections | Implemented | `recent_connections` |
| — | Reopen last tabs (opt-in) | Implemented | `general.reopenLastTabs` |

## Workspaces, commands, tools (M2/M3)

| ID | Feature | Status | Evidence |
|---|---|---|---|
| FR-10 | Recursive split panes (row/column) | Implemented | store + App; e2e "splits a tab" |
| FR-10 | Workspace snapshots (persist panes incl. ad-hoc) | Implemented | `WorkspacesControl`, e2e save/restore |
| FR-11 | Command Manager (folders, vendors, CRUD) | Implemented | `CommandManagerPanel` |
| — | Vendor profiles (pager/prompt/backspace/highlight/commands preset) | Implemented | `vendors.ts`, SessionEditor; e2e |
| FR-20 | Runbooks (saved expect scripts) + recorder | Implemented | `runbooks` table, `RunbooksPanel`; e2e |
| — | Login scripts / expect per-device (send/sendline/waitfor/sleep) | Implemented | `expect.ts`, `runConnectActions`; e2e |
| — | Auto pager-disable on connect (Huawei/Cisco/Juniper/MikroTik presets) | Implemented | SessionEditor → On connect |
| — | Auto-logging per device + Logs browser (export) | Implemented | `LogsPanel`, `log_read` (dir-confined) |
| — | SFTP browser (list/mkdir/rename/delete + upload/download) | Implemented | `sftp/`, `FileBrowserPanel`; parser tests |
| FR-06 | Duplicate/clone tab + drag-reorder tabs | Implemented | store + TabBar; e2e |
| FR-06 | Auto-reconnect dropped sessions (bounded) | Implemented | Settings → General |
| FR-08 | Multi-colour highlight rules + copy-on-select | Implemented | `TerminalPane` decorations |
| FR-10 | Draggable split-pane dividers | Implemented | `PaneDivider`, `adjustSizes` |
| — | Per-device output encoding (UTF-8/GBK/Big5/Latin) | Implemented | `decodeOutput` + SessionEditor |
| — | Bell → OS notification when unfocused | Implemented | `TerminalPane` |
| FR-11 | Button Bar (Insert vs Send) | Implemented | `ButtonBar`, e2e |
| FR-12 | Command Composer + scoped broadcast + arm/review | Implemented | `CommandComposer`, e2e |
| FR-13 | Active Sessions manager (multi-select actions) | Implemented | `ActiveSessionsPanel` |
| FR-16 | Import/export CSV/TSV + JSON (no secrets) | Implemented | `csv.test.ts`, `ImportExportPanel` |
| FR-18 | SSH tunnels (`-L`/`-R`/`-D`, audited argv) | Implemented | `tunnel::tests`, `TunnelsPanel` |
| FR-19 | Credential inventory (named + tags + username + kind) in OS keyring | Implemented | CredentialsPanel; metadata in `credentials` table |
| FR-19 | Device references one credential (`credentialRef`) instead of per-node passwords | Implemented | SessionEditor credential select; e2e |
| FR-19 | Opt-in login-password autofill via `SSH_ASKPASS` (OpenSSH) and native engine password auth | Implemented | `openssh_pty` askpass test; no `sshpass`; 0600 temp, removed on close |
| FR-20 | Automation API + step runner (`send`/`waitFor`/`sleep`) | Implemented | ring buffer + `automation_run`, e2e |
| — | SSH advanced options (compression, X11, agent forwarding) | Implemented | `security::tests`, Settings → SSH |
| — | SSH certificates + PKCS#11 provider (`-o CertificateFile`/`PKCS11Provider`) | Implemented | `security::tests` |
| — | Native Rust SSH engine (`russh`) behind `ConnectionProvider` | Implemented | `russh_ssh.rs`; strict known_hosts; Settings → SSH engine |
| — | Accessibility basics (dialog roles, aria-labels, keyboard ops) | Implemented | dialog `aria-label`, labelled icon buttons |
| — | Build/packaging `.deb` (binary, icons, `.desktop`) | Tested (build) | `tauri build` artifact verified (3.31 MiB) |

## Native SSH engine (M4) — behaviour

- Opt-in per settings (`SSH engine: native`); the default remains the OpenSSH
  subprocess, which is never silently replaced.
- Host keys are checked against `~/.ssh/known_hosts`; unknown **and** changed
  keys are rejected — there is no auto-accept.
- Authentication: SSH agent, then an identity file (`~/.ssh/id_ed25519`,
  `id_ecdsa`, `id_rsa`, or the profile's file).
- Deliberate limits reported as errors, not silent fallbacks: no `ProxyJump`,
  no password/keyboard-interactive auth.

## Not yet done

- M1 lab exit gates: AT-01, AT-05, AT-14 (20-session soak) and AT-15
  (interacting with the installed `.deb` from the desktop) require a real
  OpenSSH lab host and an interactive GUI session. The `.deb` builds and is
  structurally verified (binary + icons + `OpsTerm.desktop`).
- A full WCAG accessibility audit (screen-reader pass, focus-trap in dialogs).
- AppImage bundle target (build with `npm run tauri:build -- --bundles appimage`;
  requires network to fetch the appimage tooling).

## Security posture

- No `StrictHostKeyChecking=no`, no `UserKnownHostsFile=/dev/null`, no
  `sshpass`; every spawn is a structured argv with a validated absolute binary.
- Telnet is unencrypted and labelled **INSECURE** before and during use.
- Secrets live only in the OS keyring; never in SQLite, logs, argv or backups.
- Broadcast is off by default, shows targets explicitly and requires arming for
  more than one target, with per-target results.
