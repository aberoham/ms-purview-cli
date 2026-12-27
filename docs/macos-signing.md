# macOS release signing

macOS release binaries use Developer ID with the stable identifier
`com.aberoham.purview`, hardened runtime, and an Apple timestamp. Signing
fails closed when credentials are missing or the signature does not match the
configured team and identity.

The `release` GitHub environment holds `MACOS_CERTIFICATE_P12_BASE64` (the
base64-encoded, password-protected Public-Key Cryptography Standards #12
(PKCS #12) certificate and private-key bundle) and
`MACOS_CERTIFICATE_PASSWORD`. Its variables are `MACOS_SIGNING_IDENTITY`
(the certificate Secure Hash Algorithm 1 (SHA-1) fingerprint) and
`APPLE_TEAM_ID`. Restrict this environment to the release tags accepted by the
workflow. Require approval by `aberoham`, allow self-review, and disable
administrator bypass. Protect `v*` tags with an admin-only
creation/update/deletion ruleset. Keep these live settings in place: the job
actor guard is defence in depth and cannot replace server-side controls. Review
the tagged workflow and signing script before approving a deployment.

The signing helper imports into a temporary keychain under `RUNNER_TEMP`,
adds the committed Apple public G2 intermediate certificate
(`.github/certificates/DeveloperIDG2CA.pem`, from
https://www.apple.com/certificateauthority/DeveloperIDG2CA.cer), and restores
the original keychain search list during unconditional cleanup. It does not
change certificate trust or import credentials into the login keychain.

The signing job also notarises each binary with the team API key.
`APPLE_NOTARY_KEY_P8_BASE64` is a `release` environment secret;
`APPLE_NOTARY_KEY_ID` and `APPLE_NOTARY_ISSUER_ID` are variables. The key
reaches only the sign step, and is decoded into a private temporary directory
for one submission. The job fails unless Apple returns `Accepted`. A bare
binary cannot be stapled, so Gatekeeper checks the ticket online the first
time a quarantined copy runs.

Signing runs after compilation and before release checksums are generated.
Both macOS builds are compiled and signed on the maintainer's own runner, an
Apple silicon Mac that gives each job a clean virtual machine and deletes it
afterwards. The repository variable `MAC_RUNNER` holds its label; when it is
unset the jobs use GitHub's Intel image. After notarisation and credential cleanup,
the signing job smoke-tests the signed archive (running `purview version`, `purview --help`,
`purview kql` with no configuration, and `.github/scripts/smoke-fixtures.sh`
against generated fixtures), the Intel one through Rosetta. GitHub's Intel
image cannot run the Apple silicon archive, so there only the
`verify-apple-silicon` job, which runs the same commands on it, does. The release does not wait for
that job, because GitHub at times has no arm64 macOS runner to give it: when
it never started, run it again, or run the smoke test on the published archive
on an Apple silicon Mac. The release job then attests build provenance for every archive as
published, including the signed macOS ones. Keep the signing identifier stable
across versions: changing it, or signing with another certificate, makes macOS
treat the binary as a different program, so existing keychain items ask for
approval again. Do not re-sign these release binaries with a local
certificate.
