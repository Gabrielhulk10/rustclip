# Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org).

**Status:** the project is applying to SignPath Foundation. Until the application is accepted, the released files have no
Windows signature, and Windows warns whoever opens them.

## What gets signed

Only the programs and the installer of this project, built by [GitHub Actions](.github/workflows/release.yml) from the source
code on the `main` branch of this repository. Files built on somebody's PC are never signed.

## Team roles

- Committers and reviewers: [Gabrielhulk10](https://github.com/Gabrielhulk10)
- Approvers: [Gabrielhulk10](https://github.com/Gabrielhulk10)

Changes proposed by anybody else go through a pull request, and reach `main` only with the approval of a reviewer. Every release
needs the manual approval of an approver. Everybody in the team uses two-factor authentication.

## Privacy policy

See [PRIVACY.md](PRIVACY.md).

## Reporting a problem

If a released file looks wrong, open an [issue](https://github.com/Gabrielhulk10/rustclip/issues). A signed file that breaks the
rules of SignPath Foundation can also be reported to support@signpath.io.
