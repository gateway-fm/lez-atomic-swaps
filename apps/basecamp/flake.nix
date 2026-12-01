{
  description = "LEZ atomic-swap Maker and Taker Basecamp packages";

  # The builder Basecamp 0.4.0 builds its own apps with (c1572d8f): it builds
  # a desk's .rep backend as the core module `<desk>_backend` ("backend":
  # "module" in metadata.json), the only backend Basecamp 0.4.0 starts for an
  # installed app (ADR 0227). Chat and its Delivery runtime keep their own
  # release's builder; the desks only take their interfaces.
  inputs = {
    logos-module-builder.url = "github:logos-co/logos-module-builder/c1572d8fab858151e2547c752a856dc96215c290";
    chat_module.url = "github:logos-co/logos-chat-module/v0.4.0";
    logos-delivery-module.follows = "chat_module/logos-delivery-module";
  };

  outputs = inputs@{ logos-module-builder, logos-delivery-module, ... }:
    let
      commonSource = ./common;
      injectCommon = ''
        cp ${commonSource}/local_json_rpc_client.h src/local_json_rpc_client.h
        cp ${commonSource}/local_json_rpc_client.cpp src/local_json_rpc_client.cpp
        cp ${commonSource}/logos_chat_bridge.h src/logos_chat_bridge.h
        cp ${commonSource}/logos_chat_bridge.cpp src/logos_chat_bridge.cpp
        cp ${commonSource}/node_market.h src/node_market.h
        cp ${commonSource}/node_market.cpp src/node_market.cpp
        cp ${commonSource}/lez_role_signer.h src/lez_role_signer.h
        cp ${commonSource}/lez_role_node.h src/lez_role_node.h
        cp ${commonSource}/lez_network_host.h src/lez_network_host.h
        cp ${commonSource}/lez_zcash_host.h src/lez_zcash_host.h
      '';
      nixpkgsFor = system: logos-module-builder.inputs.nixpkgs.legacyPackages.${system};
      withKit = system: role: import ./common/package-source.nix {
        pkgs = nixpkgsFor system;
        inherit role commonSource;
        roleSource = ./. + "/${role}";
      };
      packageFor = system: role: logos-module-builder.lib.mkLogosQmlModule {
        src = withKit system role;
        configFile = ./. + "/${role}/metadata.json";
        flakeInputs = { delivery_module = logos-delivery-module; } // inputs;
        preConfigure = injectCommon;
      };
      probe = logos-module-builder.lib.mkLogosQmlModule {
        src = ./maker;
        configFile = ./maker/metadata.json;
        flakeInputs = { delivery_module = logos-delivery-module; } // inputs;
        preConfigure = injectCommon;
      };
      makerFor = system: packageFor system "maker";
      takerFor = system: packageFor system "taker";
      # The LEZ Network desk: hosts the LEZ network's Bedrock node in a
      # Basecamp (deploy: the network service).
      networkFor = system: packageFor system "network";
      # The Zcash Node desk: hosts a Zcash node (zebrad_module) in a Basecamp
      # (deploy: the zebra service, the devnet's shared Regtest chain).
      zcashFor = system: packageFor system "zcash";
      # Qt Remote Objects creates local sockets below TMPDIR. Nix's default
      # per-build directory can exceed Linux's AF_UNIX path limit before the
      # module-specific socket name is appended, so keep the official test
      # harness unchanged while giving it a short private runtime root.
      withShortRuntimePath = package: package.overrideAttrs (previous: {
        buildCommand = ''
          export TMPDIR=/tmp/lez-ui
          export XDG_RUNTIME_DIR="$TMPDIR"
          mkdir -p "$TMPDIR"
          chmod 0700 "$TMPDIR"
          ${previous.buildCommand}
        '';
      });
      systems = builtins.attrNames probe.packages;
    in {
      # `-lgx-portable` is the release package (variant linux-amd64 /
      # linux-arm64, the libraries it needs beside the plugin), what logosctl
      # and Basecamp install; `-lgx` and `-install` are the builder's
      # development builds (variant `<platform>-dev`, libraries from
      # /nix/store), which logosctl refuses.
      packages = builtins.listToAttrs (map (system: let maker = makerFor system; taker = takerFor system; network = networkFor system; zcash = zcashFor system; in {
        name = system;
        value = {
          lez-maker-ui = maker.packages.${system}.default;
          lez-maker-ui-lgx = maker.packages.${system}.lgx;
          lez-maker-ui-lgx-portable = maker.packages.${system}.lgx-portable;
          lez-maker-ui-install = maker.packages.${system}.install;
          lez-maker-ui-integration-test = withShortRuntimePath maker.packages.${system}.integration-test;
          lez-taker-ui = taker.packages.${system}.default;
          lez-taker-ui-lgx = taker.packages.${system}.lgx;
          lez-taker-ui-lgx-portable = taker.packages.${system}.lgx-portable;
          lez-taker-ui-install = taker.packages.${system}.install;
          lez-taker-ui-integration-test = withShortRuntimePath taker.packages.${system}.integration-test;
          lez-network-ui = network.packages.${system}.default;
          lez-network-ui-lgx = network.packages.${system}.lgx;
          lez-network-ui-lgx-portable = network.packages.${system}.lgx-portable;
          lez-network-ui-install = network.packages.${system}.install;
          lez-zcash-ui = zcash.packages.${system}.default;
          lez-zcash-ui-lgx = zcash.packages.${system}.lgx;
          lez-zcash-ui-lgx-portable = zcash.packages.${system}.lgx-portable;
          lez-zcash-ui-install = zcash.packages.${system}.install;
          default = maker.packages.${system}.default;
        };
      }) systems);
      checks = builtins.listToAttrs (map (system: let maker = makerFor system; taker = takerFor system; in {
        name = system;
        value = {
          lez-maker-ui = withShortRuntimePath maker.packages.${system}.integration-test;
          lez-taker-ui = withShortRuntimePath taker.packages.${system}.integration-test;
        };
      }) systems);
      apps = builtins.listToAttrs (map (system: let maker = makerFor system; taker = takerFor system; in {
        name = system;
        value = {
          maker = maker.apps.${system}.default;
          taker = taker.apps.${system}.default;
          default = maker.apps.${system}.default;
        };
      }) systems);
    };
}
