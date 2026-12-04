# ADR 0227 — The desks run on Basecamp 0.4.0, each backend a core module

Status: Accepted, 2026-12-01.

```mermaid
flowchart LR
    subgraph B["Basecamp 0.4.0"]
        V["desk view (QML)"]
        BE["&lt;desk&gt;_backend<br/>core module, own logos_host"]
        M["lez_core 0.8.0, lez_swap_node,<br/>chat_module, blockchain_module, ..."]
    end
    V -- "view_endpoint, then QtRO<br/>(only the view may call it)" --> BE
    BE -- "modules()" --> M
```

## Context

The Logos modules that target LEZ v0.4.1 (`lez_core` 0.8.0, our patched
`0.8.0-sign.1`, and `blockchain_module` 0.4.0) speak Logos protocol 0.9.0.
Basecamp 0.2.0 speaks protocol 0.2.0: a desk's call into those modules never
returns, and no `lez_core` for LEZ v0.4.x speaks 0.2.0. The desks therefore
move to Basecamp 0.4.0 (`4ae39f36`), whose host speaks protocol 0.9.0.

Basecamp 0.4.0 runs an installed app's C++ backend in one of two ways
(`app/PluginLoader.cpp`):

- the old way, in a `ui-host` process next to the view. It is marked
  deprecated ("ui-host will be removed in the next breaking release"), and
  on the lez04 devnet the LEZ Network desk built that way never came up
  ("Timeout waiting for ui-host ready signal for lez_network");
- as the core module `<app>_backend` shipped in the app's package
  (`"backend"` in its manifest). Basecamp registers it with the core,
  restricts it so that only the app's view may call it, loads it in its own
  `logos_host` like any module and hands the view a private channel to it.
  It refuses any other name ("its backend must be named
  lez_network_backend").

The module builder that Chat v0.4.0 pins (`c99a5f82`) can only build the
old kind: it copies `"backend": "module"` into the manifest as it is, which
Basecamp refuses. The builder Basecamp 0.4.0 builds its own apps with
(`c1572d8f`, "build a ui_qml app's .rep backend as a core module") builds the
backend as `<app>_backend_plugin` and writes `"backend": "<app>_backend"`.

## Decision

1. **Basecamp 0.4.0.** The four desks (LEZ Maker, LEZ Taker, LEZ Network,
   Zcash Node) are built for and run in Basecamp 0.4.0.
2. **Each desk's backend is a core module.** Every desk's `metadata.json`
   says `"backend": "module"`; its backend class derives
   `LogosModuleContext` (the context of a core module) instead of
   `LogosUiPluginContext`. Nothing else in a backend changes: it still calls
   its modules through `modules()`. The views only use `logos.module()` and
   `logos.watch()` on their own backend, which is all a module backend's view
   may reach.
3. **The builder is pinned by commit.** `apps/basecamp/flake.nix` and the
   two role catalog flakes take `logos-module-builder` at `c1572d8f`, as their
   own input, instead of following Chat's. Chat v0.4.0 and the Delivery it
   pins keep their own builder; the desks take only their interfaces.
4. **Delivery's interface comes from its module.** Chat v0.4.0 no longer
   ships a copy of Delivery's interface (`rust-lib/deps/delivery_module.lidl`);
   `delivery_module` is a universal module, and the builder reads its API from
   the `delivery_module` input. The desks drop that override.
5. **Icons are 256x256 PNGs.** The package builder refuses any other icon
   (logos-package, icon contract); each desk's icon is rendered from its old
   SVG.

`scripts/check-m6-basecamp-package-contract.mjs` holds all five.

## Alternatives rejected

- **Stay on Basecamp 0.2.0.** It cannot call a protocol-0.9.0 module, and
  there is no `lez_core` for LEZ v0.4.x that speaks protocol 0.2.0.
- **Headless role Nodes only** (logoscore with `lez_core`, no Basecamp). The
  desks are the product, and the full regression drives them.
- **Keep the ui-host backend** and debug its start. Basecamp 0.4.0 marks it
  deprecated and says it goes in the next breaking release; the module
  backend is the way Basecamp's own apps are built.
- **Follow Chat's builder (`c99a5f82`).** It cannot build a module backend.
- **A builder newer than `c1572d8f`.** Basecamp 0.4.0's own apps are built
  with `c1572d8f`; a newer one would be tested against nothing Basecamp
  ships.

## Consequences

- A desk's backend runs in its own process with its own data folder
  (`instancePersistencePath()`); it is loaded when the desk opens and
  unloaded when it closes. The environment Basecamp starts with reaches it,
  as it reaches every module.
- Basecamp's intents module warns that it cannot read
  `<app>_backend/metadata.json` in the installed desk. The desks provide no
  intents; the warning has no effect.
- Moving to the next builder or Basecamp is a change of this pin and a
  re-run of the desk tests.
