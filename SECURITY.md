# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `0.1.x` | Yes |

As `timf` is currently pre-1.0, security fixes will be shipped in the latest `0.1.x` release.

## Reporting a Vulnerability

**Please do not report security vulnerabilities in public GitHub Issues.**

Use **GitHub Security Advisories** ("Report a vulnerability" under the Security tab) to submit details privately. Include:

- Affected version and build variant (`CPU` or `Vulkan`)
- Steps to reproduce or a minimal proof of concept
- Impact assessment (e.g., credential exposure, arbitrary file write, unsafe URL handling)

We aim to acknowledge reports within **72 hours** and coordinate a fix before public disclosure.

## Security Design Highlights

- **Credential isolation**: API keys are stored in Windows Credential Manager, never in `config.toml` or logs.
- **Transport hardening**: Non-local API endpoints require HTTPS; HTTP redirects are disabled on credentialed clients; URLs containing embedded userinfo or query secrets are rejected.
- **Verified downloads**: Model artifacts and the `sherpa-onnx` static archive are verified against expected sizes and SHA-256 hashes before use.
- **Safe persistence**: Config and meeting session snapshots use atomic write + rename; corrupt configs are backed up to `.corrupt.bak`.
