# Security

## Reporting a vulnerability

Please do not open a public issue. Report it privately instead: on the repository's
**Security** tab, choose **Report a vulnerability**
([direct link](https://github.com/Werroks/Wercode/security/advisories/new)). Only the
maintainer sees the report. You will get an answer, and a fix goes into a new release as
soon as it is ready.

Only the latest release is supported. Wercode installed from a release updates itself, so
a fix reaches everyone without them doing anything.

Things worth reporting, for example:

- the updater installing something that is not a Wercode release;
- a downloaded language server that is not the one Wercode asked for;
- output printed in the terminal that makes Wercode run a command, open a file or change
  a file without the user asking for it.

## How releases are made

Every release is built by GitHub Actions from the tagged commit of this repository; nobody
builds a release on their own computer. The release page lists the SHA-256 checksum of each
file in `SHA256SUMS.txt`. Wercode downloads updates over HTTPS from the releases of this
repository only, and installs one only if its checksum matches the one published with it.
