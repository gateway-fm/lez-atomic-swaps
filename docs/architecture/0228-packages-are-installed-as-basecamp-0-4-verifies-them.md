# ADR 0228 — The images install each package as Basecamp 0.4.0 verifies it

Status: Accepted, 2026-12-01.

```mermaid
flowchart LR
    L["release package (.lgx)<br/>manifest.json, assets/, variants/&lt;v&gt;/"]
    S["stage-basecamp-package.sh,<br/>role Node images"]
    I["installed tree<br/>variant files + assets/ + manifest.json (as packaged) + variant"]
    B["Basecamp 0.4.0<br/>lgx_verify_installed_tree"]
    L --> S --> I --> B
```

## Context

The images install our desks and modules from their release packages
without Basecamp's package manager: `deploy/scripts/stage-basecamp-package.sh`
for the Basecamp image, a `RUN` step in the maker-node and taker-node images
for the role's Node package. For Basecamp 0.2.0 they rewrote each manifest's
dependencies to bare names, the only form 0.2.0 read, and copied only the
variant's files.

Basecamp 0.4.0 checks an installed app against the hashes of the manifest
beside it before it loads anything, its backend included
(`app/utils/InstalledIntegrity.cpp`, liblgx `lgx_verify_installed_tree`). The
hashes cover the variant's files and the package's `assets/`. A tree without
`assets/` is refused as "its files were modified or damaged since it was
installed". It reads both forms of dependency entry
(`utils/DependencyEntry.h`), so the rewrite has nothing left to do.

## Decision

An installed package is what Basecamp 0.4.0's package manager would have
written (logos-package-manager `extractLgxPackage`): the variant's files, the
package's `assets/` beside them, its `manifest.json` byte for byte as the
package carries it (and `manifest.sig` when there is one) and a `variant`
file. The dependency rewrite is removed from the staging script and from both
role images. The pinned manifests that `pin-package-dependencies.sh` writes
change only the dependency list, which the hashes do not cover, so they still
verify.

## Alternatives rejected

- **Install with Basecamp's package manager in the image build.** It would
  need the manager's daemon in a build step, and a catalog or file install for
  each package; the layout it writes is small and stated in its source.
- **Keep the bare names.** Nothing reads them any more, and a rewritten
  manifest cannot carry a signature.

## Consequences

`deploy/tests/test_package_dependencies.py` checks the staged layout (manifest
unchanged, assets present) and that the role images copy the manifest as it
is.
