# Discord Quest Completer

A lightweight Windows desktop app for completing Discord Quests and managing local game activity sessions — packaged as a single standalone executable with no external runtime required.

Developed by [CZ4B](https://github.com/CZ4B).

> [!WARNING]
> **Use at your own risk.** Automating Discord Quests or connecting your account token to third-party tools may violate Discord's Terms of Service and carries a risk of quest restrictions, account flags, or a permanent account ban.

## Features

- **My Quests Gallery:** Browse all your Discord quests with artwork, rewards, expiry dates, live progress bars, search, status pills, and quest type filters.
- **Desktop, Video & Activity Quests:** Accept quests in-app and complete **Desktop**, **Video** (desktop & mobile), and **Activity** quests automatically.
- **Searchable Game Library:** Built-in game database that works offline and refreshes online automatically.
- **Queue & Timers:** Run sessions with optional timers (`15m`, `30m`, `1h`, or custom up to 24h) or queue multiple games and video quests back-to-back.
- **One-Click Discord Connection:** Automatically connects to Discord for Activity quests and restores Discord to normal mode when you close the app.
- **Standalone Windows Binary:** No Rust or Visual C++ Redistributable installation needed.

## Getting Started

1. Download `DiscordQuestCompleter.exe` (or the Windows x64 ZIP) from the [Releases page](https://github.com/CZ4B/Discord-Quest-Completer/releases).
2. Run `DiscordQuestCompleter.exe` on Windows x64.
3. Choose a tab at the top:
   - **My quests** — connect your Discord account to view, accept, and complete quests.
   - **Game library** — pick any game to start a local session or build a timed queue.

## Using My Quests

### Sign In
- The login screen automatically detects signed-in accounts from your local **Discord**, **Discord PTB**, and **Discord Canary** installations. Select an account and click **Connect to Discord** (or expand **Use a token instead** to sign in manually).
- Enable **Remember me** to stay signed in across launches. Use **Logout** at any time to disconnect and remove the saved login.

### Supported Quests

| Quest Type | How It Works |
| --- | --- |
| **Desktop** | Click **Accept Quest**, then **Complete the quest** (or **+ Queue**). Runs a local session until Discord confirms completion. |
| **Video** | Click **Accept Quest**, then **Complete the quest** (or **+ Queue**). Completes automatically in the background; stopping early saves your progress. |
| **Activity** | Click **Accept Quest**, then **Complete the quest** to open the step-by-step guide. Open the Activity in Discord, accept any permission prompt, and click **Start Quest**. |

Other unsupported quest types show **View in Discord** so you can open them directly.

### Filters & Settings
- Use the **search bar**, **status pills** (`All`, `Available`, `In progress`, `Completed`, `Claimed`), **Filters** menu (filter by quest type or status), and **Sort** dropdown (`Suggested`, `Ending soon`, `A - Z`) to quickly find quests.
- Open **Settings** to adjust video speed (`0.5x`–`2.0x`), update interval, Activity wait presets (`Quick`, `Balanced`, `Relaxed`), and automatic Discord launch/restore behavior.

## Game Library & Queue

Select any game in **Game library**, optionally set a duration under **Run for**, and click **Start** or **+ Queue**. Click **Queue** in the top bar to open the shared queue panel.

| Control | Action |
| --- | --- |
| **Start / Pause / Resume** | Start, pause, or resume processing queued items. |
| **Skip / Stop** | Move to the next item or stop the active session. |
| **+5 min** | Extend the active timed session by 5 minutes. |
| **Up / Remove / Clear** | Reorder waiting items or remove them from the queue. |

> Only one session runs at a time. Closing the app automatically stops active sessions and restores Discord to normal mode if needed.

## Privacy & Security

- **Local-only login storage:** **Remember me** is off by default. When enabled, your login is encrypted per-user with Windows DPAPI (`%LOCALAPPDATA%\DiscordQuestCompleter\credentials\token.dpapi`).
- **Read-only account detection:** Automatic account detection only reads local official Discord profiles and never signs in or saves anything without your click.
- **HTTPS only:** All Discord requests require HTTPS and never log tokens.
- **Offline mode:** Launch with `--offline` to use the bundled game library with all network requests disabled.

## Build from Source

Requires Windows x64, Rust 1.88+ (MSVC toolchain), Visual Studio Build Tools (**Desktop development with C++**), and the Windows SDK.

```powershell
cargo build --release --locked
.\target\x86_64-pc-windows-msvc\release\DiscordQuestCompleter.exe
```

Run formatting, lint, and test checks:

```powershell
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

## License

Licensed under the [MIT License](LICENSE).
