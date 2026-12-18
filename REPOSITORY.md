# Repository map

Start with the [install guide](README.md#install) to run Freefall or [contributing guidelines](CONTRIBUTING.md) to propose changes.

| What you want to change | Where to work |
| --- | --- |
| Windows buttons, tray and settings | [App entry point](clients/windows/src/win/app.rs) and [Windows client](clients/windows/) |
| Installer files, shortcuts or verification | [Windows packaging](clients/windows/packaging/README.md) |
| Shared Rust behavior and messages | [Core](clients/core/) and [protocol types](clients/protocol/) |
| Agent logic and provider integrations | [Python package](src/freefall/) and [tests](tests/) |
| Communication between clients and the agent | [Wire protocol](protocol/README.md) and [client architecture](clients/MONOREPO.md) |
| Platform clients | [macOS](app/), [Windows](clients/windows/) and [Linux](clients/linux/) |
| Project automation | [Scripts](scripts/) and [CI workflow](.github/workflows/ci.yml) |
| README media and public site | [Assets](assets/) and [website](docs/) |

## Where files belong

- Keep source, tests, dependency locks and packaging scripts in Git. Update the relevant guide alongside a behavior change.
- Keep Python environments in `.venv/`, Rust builds in `clients/target/` and MSI staging in `clients/windows/packaging/out/`. These are generated locally. Save any installer you need before cleaning build output.
- Share an MSI as a build artifact with its SHA-256 and source revision. Record any local changes. A version number alone cannot identify an exact binary.
- Keep API keys and user settings outside the checkout. Windows stores app preferences in `%APPDATA%\Freefall\app.txt`. Use [.env.example](.env.example) for placeholders only. Exclude personal screenshots, audio, logs and databases from commits and issue reports.

Before submitting, review `git status --short` and `git diff --cached`. Use `git check-ignore -v <path>` to identify the rule hiding a file.
