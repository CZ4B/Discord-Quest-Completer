# Discord Quest Completer

A Windows desktop application for managing local game activity sessions, built with Rust and egui.

The application reads Discord's game database and creates temporary local processes using the selected game's executable name and folder structure. You can start a session without a time limit, set a timer, or queue several sessions to run one after another. Activity detection and quest progress are handled by Discord.

Developed by [CZ4B](https://github.com/CZ4B).

## Features

- Searchable game library with an embedded database for offline use.
- Account-specific **My quests** tab loaded from Discord, with search, status filters, task progress, and rewards.
- Game artwork loaded on demand and cached locally.
- Optional session timers, from one second to 24 hours.
- Game windows with artwork and a centered countdown or elapsed-time display.
- A sequential queue with individual durations, editing, and reordering.
- Pause, resume, skip, stop, and extend controls.
- One active game session at a time, including across launcher instances.
- Automatic child-process shutdown when the launcher exits.
- Stable release checks with links to the available version.
- A standalone Windows executable with the database and application icon embedded.

## Getting started

1. Open the [Releases page](https://github.com/CZ4B/Discord-Quest-Completer/releases).
2. Download `DiscordQuestCompleter.exe`, or download and extract the Windows x64 ZIP.
3. Run `DiscordQuestCompleter.exe` on Windows x64.
4. Search for a game and select it from the library.
5. Leave **Run for** empty for an unlimited session, or enter a duration in minutes and seconds.
6. Click **Start** beside an executable to start a session immediately, or use **+ Queue** to add it to the queue.

The release executable runs without a Rust installation. On startup, the launcher loads its embedded game library and attempts to refresh it online. If the refresh fails, the embedded library remains available.

## My quests

The gallery opens with **All quests** selected by default. Use **Filters** to narrow the list by status.

Open **My quests**, enter your Discord authorization token in the masked field, and click **Connect**. The app sends a read-only `GET https://discord.com/api/v9/quests/@me` request with the token in the `Authorization` header. The list belongs to that account; it is not inferred from the running Discord client. This build uses the **Remember me** fallback rather than importing session credentials from Discord's private storage or process memory. Discord's documented [RPC authorization](https://docs.discord.com/developers/topics/rpc#authenticating) returns OAuth2 access tokens, which are different from the session token used here.

**Remember me** is off by default. Without it, tokens remain in memory for the current launcher session. When selected, a token is saved only after a successful connection, then restored and used to reconnect on the next online launch. Storage is `%LOCALAPPDATA%\DiscordQuestCompleter\credentials\token.dpapi`, encrypted using Windows DPAPI in current-user scope, with an integrity check and no application-managed encryption key. Only encrypted bytes are written, including during atomic file replacement. Corrupted or undecryptable records are rejected; encryption failures never fall back to plaintext. Managed token buffers are zeroized when released. `--offline` skips credential restoration and automatic connection.

**Logout** at the upper right clears the local token and remembered login, stops the account's active quest session, and removes its waiting quests. Ordinary library sessions are retained. The connection form returns so you can connect again. Editing a restored token or turning off Remember me also removes the previous saved login. Storage/deletion errors are shown with a retry action. Logout removes this application's copy; it does not revoke the original Discord session. Changed or revoked tokens must be entered again. DPAPI protects stored data for the Windows user; it cannot protect against malware or an attacker already controlling that Windows account. See [Microsoft's DPAPI documentation](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata).

Publishing the source does not disclose a decryption key: Windows manages the secret, and the public DPAPI entropy constant is only an application namespace. Authenticated requests require HTTPS and reject redirects. Authorization headers are marked sensitive for debug formatting; token validation errors do not include token values. The masked input discards its undo history each frame so Logout cannot be undone to restore a previous token. Encrypted `*.dpapi` files are excluded from Git even if copied into the checkout. These measures reduce exposure, but tokens must still exist in process memory while used; UI, HTTP, and operating-system buffers cannot all be guaranteed to be wiped by this application. Do not commit real credentials or share process dumps containing an active login.

Quests appear in a responsive gallery of up to three cards per row, with Discord banner artwork, game logos, publisher names, rewards, expiry dates, and progress. Public artwork loads in the background without the account token and uses a placeholder when unavailable. Use search and **Filters** to find available, in-progress, completed, claimed, expired, or upcoming quests. Sort by **Suggested**, **Ending soon**, or **A - Z**. Open a card's **...** menu for the full reward and task details, including whether one or all tasks are required. Only quests in the API's `quests` array are displayed; `excluded_quests` are not added to the list. Click **Refresh** to update progress.

Quest-list requests build `X-Super-Properties` from public Discord stable-release metadata: the desktop version is read from the official [Windows x64 installer redirect](https://discord.com/api/downloads/distributions/app/installers/latest?arch=x64&channel=stable&platform=win) without downloading the installer, and the build number is read from metadata in [Discord's app page](https://discord.com/app) without executing scripts. The complete platform/version context is required for the full quest catalog. Checks run in the existing request worker on the first quest fetch, then at most once every six hours per app session. Metadata requests have no account token and use short timeouts. If either source fails or has an unrecognized format, the last complete valid pair is kept (initial fallback: version `1.0.9270`, build `681709`) and another check is allowed after 15 minutes. Offline mode makes no quest or metadata requests. The application keeps its own User-Agent and does not copy client session IDs, launch signatures, or fingerprints. These values describe the latest stable compatibility context, not the user's installed client version. Discord still determines which quests are returned.

The default **All Quests** view includes every quest returned in `quests`, regardless of enrollment, progress, or task type, including mobile-only and unsupported tasks. Compact icons below each banner identify **Desktop**, **Mobile**, **Video**, **Console** (Xbox/PlayStation), **Activity**, and **Other**; hover an icon for its label or open the details menu for all task alternatives. Search also accepts these categories or task names. Mobile-only videos are marked Mobile/Video; Desktop is added only when a desktop task alternative is present. The API's `excluded_quests` entries contain only IDs and are not usable quest cards.

Available quests supporting in-app enrollment have an **Accept Quest** button. Video quests use **Watch on Discord**, and `ACHIEVEMENT_IN_ACTIVITY` quests use **Launch quest in Discord**, instead. Clicking Accept sends one authenticated `POST /api/v9/quests/{id}/enroll`, preserving the quest's server-provided `traffic_metadata_sealed` value, then reloads `GET /quests/@me`. Acceptance is shown only after the returned account status confirms enrollment or completion. The request runs in the background and cannot be duplicated while pending. Refresh and quest launches wait for acceptance to finish; an existing session keeps running. Accepting does not start a session or add it to the queue. Account restrictions, expired/upcoming quests, and offline mode prevent enrollment. HTTP errors and verification challenges are shown without raw response bodies, and failed POST requests are never retried automatically. If the outcome is uncertain, refresh before trying again. This is an internal client endpoint inferred from the supplied script, not a documented public API contract; live compatibility is not guaranteed. A request already sent to Discord cannot be undone by Logout, but responses from the previous login cannot restore its local session.

For accepted `PLAY_ON_DESKTOP` quests, **Complete the quest** starts a session immediately when idle or appends it to the shared running queue. **+ Queue** adds the quest without starting a paused queue. Choose **In progress** under **Filters** to find accepted quests. Both games and non-game applications such as Firefox are supported when Discord provides Windows executable metadata. Missing applications are resolved through `GET /api/v9/applications/public?application_ids=...` using the current authorization token. IDs must match the quest and executable paths must pass validation. Resolved applications remain in the current session's library across refreshes.

Application resolution has no Firefox-specific ID, name, executable, or application-type allowlist. IDs come from `PLAY_ON_DESKTOP.applications` (falling back to the quest's application ID when that list is empty); names and Windows executables come from the matching API object. Non-game `type: 6` applications and `icon: null` are supported. Existing library metadata is reused when available. References to Firefox in test fixtures are examples, not runtime mappings.

Quest sessions check Discord's quest response approximately every 20 seconds. Only the server's completed or claimed status ends a quest successfully and allows the queue to advance automatically. The session uses the remaining desktop task duration plus a two-minute grace period, capped at 24 hours, as a time limit. A timer expiring, a closed process, or a failed status request pauses the queue without claiming success. Already completed waiting quests are removed after a successful refresh. Changing or forgetting the token stops the active quest and removes account-bound waiting quests, while ordinary library items are retained. Duplicate quest entries are blocked.

Use **Queue** beside the navigation tabs to show or hide one shared queue panel from either **Game library** or **My quests**. Its count includes the active session and waiting items. The panel adjusts its height to its contents and scrolls longer waiting lists. It provides start/resume, pause, skip, stop, reorder, remove, and clear controls. Its quest progress comes from Discord; the time limit is not a completion estimate. Normal library sessions continue to use their existing timers. Quest duration cannot be edited manually.

Accept a play quest here or in Discord before starting its desktop session. These sessions use the same local process mechanism described above; Discord remains responsible for detection and completion, and completion on a live account is not guaranteed. Available and in-progress video quests show **Watch on Discord**, including mobile-only videos. This button does not send an enrollment request: on Windows it opens `discord://-/discovery/quests` through the registered Discord protocol handler, falling back to browser Quest Home if Windows cannot dispatch the link. Start or resume the video in Discord; mobile-only quests must be watched on Discord mobile. This app only displays the refreshed progress that Discord reports. Completed videos show **Completed**. Other unsupported tasks retain **View in Discord**. Video playback, artificial video-progress submissions, client-store injection, achievement bypasses, and reward claiming are not implemented. Promotional links remain available in the card's **...** details menu. Requests and quest execution are disabled in `--offline` mode. Sessions and queues continue running when switching tabs.

Available and in-progress `ACHIEVEMENT_IN_ACTIVITY` quests show **Launch quest in Discord** without sending an enrollment request. Start the activity from Quest Home in Discord. Completed or claimed activity quests show **Completed**.

**View in Discord**, **Watch on Discord**, **Launch quest in Discord**, and **Open Discord** in quest details all use the same app-first Quest Home link. On Windows, they open the registered Discord app; if protocol dispatch fails, they fall back to the web Quest Home.

## Sessions and queue

Click **Start queue** to begin processing queued games in order. Each session ends when its timer expires or its game window closes, and the next game starts when the queue is running.

The game window displays its icon, name, and a large timer. Timed sessions show the time remaining, including changes made with **+5 min** in the launcher. Sessions without a time limit show elapsed time. Artwork uses the same local cache as the library; unavailable icons use the application icon instead.

| Control | Behavior |
| --- | --- |
| **Pause queue** | Keeps the current session running and prevents the next game from starting automatically. |
| **Resume queue** | Enables automatic progression again. |
| **Skip** | Stops the current session and starts the next queued game. |
| **Stop** | Stops the current session and pauses the queue, keeping waiting items. |
| **+5 min** | Adds five minutes to a timed session, within the 24-hour limit. |
| Duration menu | Changes a waiting item's duration, removes its time limit, or moves it up in the queue. |
| Remove / **Clear** | Removes an individual waiting item or clears all waiting items. |

A session without a timer stays active until you stop it, skip it, or close its game window. It holds up the rest of the queue while it is running. The queue is kept in memory for the current launcher session; closing the launcher stops the active game and discards waiting items.

The **...** menu contains the application version, developer credit, **Refresh library**, and **Check releases**. Refreshing the library also retries game icons that previously failed to load.

## Build from source

You need Windows x64, Rust 1.88 or newer with the MSVC toolchain, Visual Studio Build Tools with **Desktop development with C++**, and the Windows SDK.

From the project root:

```powershell
cargo build --release --locked
.\target\x86_64-pc-windows-msvc\release\DiscordQuestCompleter.exe
```

The Windows build embeds the application icon. The versioned [.cargo/config.toml](.cargo/config.toml) defaults to Windows x64 and enables static CRT linking, so the executable does not require a separately installed Visual C++ runtime. Windows system DLLs and compatible graphics support are still required. The interface uses egui's WGPU renderer with the DirectX 12 backend; it does not require an OpenGL driver.

The release workflow verifies the embedded version and assets, then inspects the executable's DLL imports with `dumpbin`. Packaging is blocked if a dynamic Visual C++/UCRT dependency is found.

To run the project checks:

```powershell
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Tests cover database parsing, executable paths, icon handling, release comparisons, timers, queue operations, and Windows process lifecycle behavior.

## License

Licensed under the [MIT License](LICENSE).
