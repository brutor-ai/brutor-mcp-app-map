# Security policy

## Reporting a vulnerability

Please do not report a vulnerability in a public issue, pull request or discussion.

Report it in one of these two ways:

1. **GitHub private vulnerability reporting.** On this repository open the **Security** tab,
   choose **Report a vulnerability** and fill in the form. Only the maintainers see the report.
2. **E-mail.** Write to [security@brutor.ai](mailto:security@brutor.ai).

Use GitHub's form if you can: it keeps the report, the discussion and the fix in one place.

Include the version or commit, how you run it, what an attacker can do and what they need
first, and the steps to reproduce it. Never send real secrets or personal data.

## What happens next

- We acknowledge your report within 3 working days.
- We tell you whether we can reproduce it and how serious we judge it to be, and we keep you
  informed while we work on it.
- We fix it in private, release the fix, and then publish a security advisory. We credit you
  in the advisory unless you ask us not to.
- Please give us reasonable time to release a fix before you publish details.

## Scope

This repository is the map MCP server and its UI bundle, a companion of
[Brutor Agent Control](https://github.com/brutor-ai/brutor-agent-control). In scope:
the binary, the embedded map UI and the container image built from this repository. Only the latest commit on `main` is supported.

A vulnerability in Brutor Agent Control itself is reported to that repository, by the same
means. Vulnerabilities in third-party crates or packages are reported to their maintainers;
tell us if we ship an affected version.
