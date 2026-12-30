# Releasing

Bump `[workspace.package] version` in the root `Cargo.toml` in its own PR and merge it. That's the whole release.

`.github/workflows/release.yml` waits for `Verify` to pass on `main`. If no `v<version>` tag exists yet, it:

1. builds `Rain.app` in release mode with the bundled `rain-eventkit-helper` binary in `Contents/MacOS/`,
2. signs inside-out (`rain-eventkit-helper`, then `Rain.app`) with the Developer ID Application certificate, hardened runtime, and `scripts/entitlements/rain.plist` (EventKit calendar access),
3. notarizes and staples `Rain.app`, then packages, signs, notarizes, and staples `Rain-<version>-arm64.dmg`,
4. checks signatures, entitlements, Gatekeeper, and staples, and runs the packaged `--smoke` suite,
5. publishes a GitHub **prerelease** `v<version>` on the CI-tested commit with auto-generated notes.

A merge that doesn't change the version does nothing. If a release run fails, re-run it or trigger `Release` manually with `workflow_dispatch` on `main`. PRs that touch the release scripts or workflow run steps 1–4 and upload the DMG as an artifact without publishing.

## Local builds

The same scripts sign ad-hoc by default (`RAIN_CODESIGN_IDENTITY` unset):

```sh
RAIN_BUILD_PROFILE=release scripts/build-app-bundle.sh
scripts/package-dmg.sh   # dist/Rain-<version>-arm64.dmg, unsigned and not notarized
```

## Secrets

These reuse the same Apple Developer ID & App Store Connect credentials as Slat/Normie (team `5U2B7W5F39`, stored in Deadbolt):

| Secret | Value |
| --- | --- |
| `CSC_LINK` | base64 of the Developer ID Application `.p12` (`base64 -i cert.p12`) |
| `CSC_KEY_PASSWORD` | the `.p12` export password |
| `APPLE_API_KEY_P8` | contents of the App Store Connect API `.p8` key |
| `APPLE_API_KEY_ID` | that key's ID |
| `APPLE_API_ISSUER` | the App Store Connect issuer UUID |

The Developer ID certificate expires after five years. When it does, the import step fails with "No 'Developer ID Application' identity". Export the renewed certificate and update `CSC_LINK` and `CSC_KEY_PASSWORD`.
