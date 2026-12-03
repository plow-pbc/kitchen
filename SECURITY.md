# Security

## Report a vulnerability

Please report security problems privately, not in a public issue. On GitHub,
open this repository's **Security** tab and choose **Report a vulnerability**.
Include:

- the output of `kitchen --version` and your OS;
- what you did, what happened, and what you expected.

Don't include real passwords, API keys, tokens, or private transcripts.

## Trust boundary

- **Local user permissions.** Kitchen runs each agent as the local user who
  opened the kitchen, with that user's filesystem and process permissions. It
  is not a sandbox against the local user or processes running as that user.
- **Per-agent config isolation.** Kitchen passes per-agent settings and plugins
  on launch and does not edit a user's global agent configuration.
- **Signed releases.** `kitchen update` verifies a minisign signature over
  `SHA256SUMS` before replacing the binary.
