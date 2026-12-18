# Test the Windows 11 ARM64 installer

Use a second Windows 11 PC with an ARM-based processor or a fresh Windows 11 ARM64 VM. Check **Settings → System → About → System type**. Start with no previous Freefall installation and an account that can approve a machine-wide install.

## Install and verify

1. Copy just the ARM64 MSI to the test PC. If using a successful [CI run](../../../.github/workflows/ci.yml), extract the **Freefall-windows-arm64-msi** artifact first. No checkout, Rust or system Python is needed.
2. In PowerShell in the download folder, run the following command with the actual filename. Compare the entire hash with the one from the trusted builder. Stop on a mismatch. Local builds may be unsigned. If Windows blocks the installer, record the warning and leave protections enabled.

   ```powershell
   Get-FileHash .\Freefall-0.2.0-arm64.msi -Algorithm SHA256
   ```

3. Double-click the MSI and approve installation. Check **Settings → Apps → Installed apps** for Freefall and look for the files under `%ProgramFiles%\Freefall`.
4. Open **Freefall App** from Start. **Freefall** opens the console. Verify that the input, microphone, Send and settings controls render and respond. In a new PowerShell window, run `where.exe freefall-windows` and check that the result is under the installation directory.
5. Select **Dry-run**. Configure a task provider using a test account. For ChatGPT, sign in to Codex on the test PC. Use a desktop without personal information. Ask “What would you do to open Notepad?” Verify a response and no desktop action. Provider requests may cost money.
6. Configure speech separately. Local speech may require additional packages and model downloads. Enable microphone access for desktop apps. Hold **Ctrl+Space**, speak, then release. Check the listening state, transcript and response. Repeat with the microphone button. Try stopping an active request and verify the app returns to idle.
7. Restart Windows, reopen the GUI and check saved settings. Quit from the tray. Uninstall through **Installed apps**. Verify the app entry, shortcuts and installation directory disappear. Open a fresh terminal and check that `where.exe freefall-windows` no longer finds this installation. Check user preferences separately. Sign out of any test accounts.

Record the Windows build, CPU, MSI hash and first failing step. Report missing provider credentials separately from installer failures. Redact secrets and screen contents before sharing diagnostics.

## Build from source

On an ARM64 build host use PowerShell 7, native Python **3.13** with pip, the .NET SDK, Rust MSVC ARM64 and the C++ tools and Windows SDK in the [source guide](../../../README.md#windows-arm64-from-source). Packaging uses Python 3.13 even if your development environment uses 3.12. Run from the repository root with network access.

```powershell
pwsh ./clients/windows/packaging/build-msi.ps1 -HostPython python -Arch arm64
Get-FileHash ./clients/windows/packaging/out/Freefall-*-arm64.msi -Algorithm SHA256
```

The [builder](build-msi.ps1) bundles Python and the agent and leaves an unsigned MSI in `out/`. For automated checks on a **disposable clean VM only**, run the following from a checkout in elevated PowerShell with the MSI in the current directory. The [check script](check-msi.ps1) silently installs and removes Freefall. Test the UI and providers manually in a separate pass.

```powershell
pwsh ./clients/windows/packaging/check-msi.ps1 -Msi (Resolve-Path ./Freefall-0.2.0-arm64.msi).Path
```
