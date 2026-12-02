# Microsoft Store MSIX template

`AppxManifest.xml.in` contains only schema-valid placeholders. Do not submit it
or replace the placeholders by hand. `build_store_msix_windows.ps1` injects the
case-sensitive identity values copied from Partner Center, creates Store assets
from `assets/app-icon.svg`, packages with Windows SDK MakeAppx, and invokes the
final-package verifier.

The resulting `.msix` is intentionally unsigned. It is a Partner Center upload
artifact: Microsoft Store re-signs it after certification. It is not a website
download or sideload package.

See `docs/release/ONLINE_RELEASE.md` and ADR-0105 for the operator workflow and
required real Store-install acceptance.
