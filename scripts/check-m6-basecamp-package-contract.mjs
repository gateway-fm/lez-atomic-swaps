#!/usr/bin/env node

import { openSync, readFileSync, readSync, closeSync, statSync } from "node:fs";
import { dirname, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const repositoryRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const basecampRoot = resolve(repositoryRoot, "apps/basecamp");
const errors = [];

// Chat v0.4.0 and the Delivery it pins; the module builder Basecamp 0.4.0
// builds its own apps with, the first that builds a desk's .rep backend as
// the core module `<desk>_backend` (ADR 0227).
const chatCommit = "2d1bb98a1876b614df6601fe6182e83b0da943da";
const chatNarHash = "sha256-7rT11tw37szjzDlDMmLFho1F5NQokLnHSis78JjL1FI=";
const deliveryCommit = "b0575d33935ed97354c4dd95878111f057110ad4";
const deliveryNarHash = "sha256-gfT1h5x6V/NLjii4Vyj8bE+rfTtvYGHP/htTIbaXfBs=";
const builderCommit = "c1572d8fab858151e2547c752a856dc96215c290";
const builderNarHash = "sha256-zK3WzqtUDQD28JaGKVwm5hM7qjeUklGj2SI7VYZomRw=";

const packages = [
  {
    directory: "maker",
    name: "lez_atomic_swap_maker",
    displayName: "LEZ Maker",
    main: "lez_atomic_swap_maker_plugin",
    icon: "icons/maker-console.png",
    environment: "LEZ_MAKER_RPC_SOCKET",
    methods: [
      "maker_health",
      "maker_local_route_save_v1",
      "maker_offer_publish_v1",
      "swap_history",
      "maker_actor_monitor_v1",
      "maker_actor_claim_v1",
      "maker_actor_refund_v1",
      "maker_wallet_balances_v1",
    ],
    slots: ["health", "chatStatus", "resetChat", "btcPublishOffer", "btcWithdrawOffer", "history", "monitor", "claim", "refund"],
    objects: [
      "makerConnection",
      "makerBtcBalance",
      "makerLezBalance",
      "makerChat",
      "makerChatStatus",
      "makerChatReset",
      "makerSellAmount",
      "makerReceiveAmount",
      "makerMinimumSats",
      "makerOfferTtl",
      "makerRate",
      "makerSpread",
      "makerSpreadInput",
      "makerNewOffer",
      "makerCreateOffers",
      "makerActive",
      "makerSwapDetails",
      "makerHistory",
      "makerActivity",
      "makerOutput",
    ],
  },
  {
    directory: "taker",
    name: "lez_atomic_swap_taker",
    displayName: "LEZ Taker",
    main: "lez_atomic_swap_taker_plugin",
    icon: "icons/taker-route.png",
    environment: "LEZ_TAKER_RPC_SOCKET",
    methods: [
      "taker_health",
      "taker_swap_initiate_v1",
      "taker_swap_list_v1",
      "taker_swap_monitor_v1",
      "taker_swap_claim_v1",
      "taker_swap_refund_v1",
      "taker_wallet_balances_v1",
    ],
    slots: ["health", "chatStatus", "connectChat", "connectOffer", "resetChat", "btcTakeOffer", "listOffers", "initiate", "listSwaps", "monitor", "claim", "refund"],
    objects: [
      "takerConnection",
      "takerBtcBalance",
      "takerLezBalance",
      "takerTakeSats",
      "takerTakeShare",
      "takerTakeOffer",
      "takerSwapDetails",
      "takerChat",
      "takerChatAddress",
      "takerChatConnect",
      "takerChatStatus",
      "takerChatReset",
      "takerOffers",
      "takerReview",
      "takerOfferId",
      "takerMakerIdentity",
      "takerEnvelopeDigest",
      "takerForeignUnits",
      "takerLezUnits",
      "takerInitiate",
      "takerProgress",
      "takerSwapId",
      "takerMonitor",
      "takerClaim",
      "takerRefund",
      "takerListSwaps",
      "takerShielding",
      "takerActivity",
      "takerOutput",
    ],
  },
];

function report(file, message) {
  errors.push(`${relative(repositoryRoot, file)}: ${message}`);
}

function read(file, purpose = "required file") {
  try {
    if (!statSync(file).isFile()) {
      report(file, `${purpose} is not a regular file`);
      return null;
    }
    return readFileSync(file, "utf8");
  } catch (error) {
    report(file, `${purpose} is unavailable (${error.code ?? error.message})`);
    return null;
  }
}

function parseJson(file, purpose) {
  const source = read(file, purpose);
  if (source === null) return null;
  try {
    return JSON.parse(source);
  } catch (error) {
    report(file, `${purpose} is invalid JSON (${error.message})`);
    return null;
  }
}

function requirePattern(file, source, pattern, message) {
  if (source !== null && !pattern.test(source)) report(file, message);
}

function rejectPattern(file, source, pattern, message) {
  if (source !== null && pattern.test(source)) report(file, message);
}

const rootFlake = resolve(basecampRoot, "flake.nix");
const flakeSource = read(rootFlake, "consumer flake");
requirePattern(
  rootFlake,
  flakeSource,
  new RegExp(`logos-module-builder\\.url\\s*=\\s*"github:logos-co\\/logos-module-builder\\/${builderCommit}"`),
  "must pin the module builder Basecamp 0.4.0 builds its apps with",
);
requirePattern(
  rootFlake,
  flakeSource,
  /chat_module\.url\s*=\s*"github:logos-co\/logos-chat-module\/v0\.4\.0"/,
  "must pin the official Chat module v0.4.0 release",
);
requirePattern(
  rootFlake,
  flakeSource,
  /logos-delivery-module\.follows\s*=\s*"chat_module\/logos-delivery-module"/,
  "must follow Chat's exact Delivery release",
);
requirePattern(
  rootFlake,
  flakeSource,
  /packageFor\s*=\s*system:\s*role:\s*logos-module-builder\.lib\.mkLogosQmlModule/,
  "must build every role package through mkLogosQmlModule",
);
for (const value of ["maker", "taker"]) {
  requirePattern(
    rootFlake,
    flakeSource,
    new RegExp(`${value}For\\s*=\\s*system:\\s*packageFor\\s+system\\s+"${value}"`),
    `must build the ${value} package through the shared package builder`,
  );
  requirePattern(
    rootFlake,
    flakeSource,
    new RegExp(`lez-${value}-ui-install\\s*=.*\\.install`),
    `must expose the official ${value} developer-install tree`,
  );
  // -lgx-portable is the release package (linux-amd64/linux-arm64) that
  // logosctl installs and from-scratch.sh stages; -lgx and -install are the
  // builder's development builds (`<platform>-dev`).
  for (const suffix of ["", "-lgx", "-lgx-portable", "-install"]) {
    requirePattern(
      rootFlake,
      flakeSource,
      new RegExp(`lez-${value}-ui${suffix}\\s*=`),
      `must expose canonical lez-${value}-ui${suffix}`,
    );
  }
  // builder c1572d8f runs a desk's UI tests against a Basecamp (`ui-tests`);
  // it has no integration-test package
  requirePattern(
    rootFlake,
    flakeSource,
    new RegExp(`${value}-ui-tests\\s*=\\s*${value}\\.apps\\.\\$\\{system\\}\\.ui-tests;`),
    `must expose the ${value} desk's UI tests as an app`,
  );
}
if (/\.integration-test\b/.test(flakeSource)) {
  report(rootFlake, "must not use the builder's integration-test package (gone since c1572d8f, ADR 0227)");
}
requirePattern(
  rootFlake,
  flakeSource,
  /lez-network-ui-lgx-portable\s*=\s*network\.packages\.\$\{system\}\.lgx-portable/,
  "must expose the LEZ Network desk's release package (the operator package)",
);
requirePattern(
  rootFlake,
  flakeSource,
  /commonSource/,
  "must inject shared local-RPC and Chat bridge sources into both isolated package builds",
);
requirePattern(
  rootFlake,
  flakeSource,
  /import \.\/common\/package-source\.nix/,
  "must build every role package from the shared derived source",
);
// The per-role flakes are what a module catalog builds (`nix build
// .#lgx-portable` inside the role directory); they must ship the same derived
// source as the aggregate flake.
for (const role of ["maker", "taker"]) {
  const roleFlake = resolve(basecampRoot, role, "flake.nix");
  const roleSource = read(roleFlake, `${role} catalog flake`);
  requirePattern(roleFlake, roleSource, /import \.\.\/common\/package-source\.nix/, "must build the catalog package from the shared derived source");
  requirePattern(roleFlake, roleSource, /roleSource\s*=\s*\.\/\./, "must derive the catalog package from this role directory");
  requirePattern(roleFlake, roleSource, new RegExp(`role\\s*=\\s*"${role}"`), `must name the ${role} role`);
  requirePattern(roleFlake, roleSource, /chat_module\.url\s*=\s*"github:logos-co\/logos-chat-module\/v0\.4\.0"/, "must pin the official Chat module v0.4.0 release");
  requirePattern(roleFlake, roleSource, new RegExp(`logos-module-builder\\.url\\s*=\\s*"github:logos-co\\/logos-module-builder\\/${builderCommit}"`), "must pin the module builder the aggregate flake pins");
}
// (The short private TMPDIR the in-build UI checks needed went with them: the
// builder's ui-tests app runs a Basecamp outside any Nix build.)
requirePattern(rootFlake, flakeSource, /delivery_module\s*=\s*logos-delivery-module/, "must map the Delivery runtime dependency");
rejectPattern(
  rootFlake,
  flakeSource,
  /--override-input|builtins\.getFlake|github:[^"\s]+\/(?:master|main|dev)(?=["\s])/,
  "must not depend on build-time overrides or floating branches",
);

const lockFile = resolve(basecampRoot, "flake.lock");
const lock = parseJson(lockFile, "consumer flake lock");
if (lock !== null) {
  const rootNode = lock.nodes?.[lock.root];
  const chatName = rootNode?.inputs?.chat_module;
  const chat = typeof chatName === "string" ? lock.nodes?.[chatName] : null;
  const deliveryName = chat?.inputs?.["logos-delivery-module"];
  const delivery = typeof deliveryName === "string" ? lock.nodes?.[deliveryName] : null;
  if (
    chat?.locked?.owner !== "logos-co" ||
    chat?.locked?.repo !== "logos-chat-module" ||
    chat.locked.rev !== chatCommit ||
    chat.locked.narHash !== chatNarHash
  ) {
    report(lockFile, "root input must pin Chat v0.4.0 to the approved commit and NAR hash");
  }
  if (
    delivery?.locked?.owner !== "logos-co" ||
    delivery?.locked?.repo !== "logos-delivery-module" ||
    delivery.locked.rev !== deliveryCommit ||
    delivery.locked.narHash !== deliveryNarHash
  ) {
    report(lockFile, "Chat must pin Delivery to the approved commit and NAR hash");
  }
  const builderName = rootNode?.inputs?.["logos-module-builder"];
  const builder = typeof builderName === "string" ? lock.nodes?.[builderName] : null;
  if (
    builder?.locked?.owner !== "logos-co" ||
    builder?.locked?.repo !== "logos-module-builder" ||
    builder.locked.rev !== builderCommit ||
    builder.locked.narHash !== builderNarHash
  ) {
    report(lockFile, "root input must pin the module builder to the approved commit and NAR hash");
  }
  if (
    JSON.stringify(rootNode?.inputs?.["logos-delivery-module"]) !==
      JSON.stringify(["chat_module", "logos-delivery-module"])
  ) {
    report(lockFile, "the Delivery input must follow the pinned Chat release");
  }
}

const commonHeader = resolve(basecampRoot, "common/local_json_rpc_client.h");
const commonSourceFile = resolve(basecampRoot, "common/local_json_rpc_client.cpp");
const commonHeaderText = read(commonHeader, "shared local-RPC header");
const commonText = read(commonSourceFile, "shared local-RPC implementation");
const chatHeader = resolve(basecampRoot, "common/logos_chat_bridge.h");
const chatSource = resolve(basecampRoot, "common/logos_chat_bridge.cpp");
const chatHeaderText = read(chatHeader, "shared Logos Chat bridge header");
const chatText = read(chatSource, "shared Logos Chat bridge implementation");
const chatContractText = `${chatHeaderText ?? ""}\n${chatText ?? ""}`;
const marketSourceFile = resolve(basecampRoot, "common/node_market.cpp");
const marketText = read(marketSourceFile, "shared Node-market adapter");
// Issue #182: the Taker desk turns an action the row carries into a button
// and an "is yours to run" note. On a Zcash swap the row between the Taker's
// lock and the Maker's is the Node's awaiting_second_lock with no action; a
// refund the Node offers there (the claim window closed with no Maker lock)
// reads as the Maker having missed its window, never as still waiting for
// the Maker's lock with a Refund beside it.
rejectPattern(marketSourceFile, marketText,
  /Refund recovers your[^;]*if it never does/,
  "must not offer the Taker's Zcash refund while the Maker is still in time to lock");
requirePattern(marketSourceFile, marketText,
  /nodeState == "refund_available" && availableAction == QStringLiteral\("refund"\)\)\s*return \{"refund_ready", "The Maker did not lock in time"/,
  "must read a Zcash refund offered with no Maker lock as the Maker having missed its window");
requirePattern(marketSourceFile, marketText,
  /nodeState == "awaiting_second_lock"\)\s*return \{"awaiting_maker_lock", "Waiting for the Maker's " \+ theirChain \+ " lock", 50,[^;]*, "", ""\}/,
  "must show the wait for the Maker's lock with no action");
const kitDir = resolve(basecampRoot, "common/qml");
const kitFiles = ["ActivityLog", "AmountLeg", "FieldLabel", "FilterTab", "LuxeButton", "LuxeCombo", "LuxeField", "LuxeSlider", "Panel", "SectionTitle", "SideToggle", "StatusStrip", "SwapRow", "Timeline"];
const kitText = kitFiles.map((name) => read(resolve(kitDir, `${name}.qml`), `shared UI kit ${name}`) ?? "").join("\n");
const packageSourceFile = resolve(basecampRoot, "common/package-source.nix");
const packageSourceText = read(packageSourceFile, "shared derived package source");
requirePattern(packageSourceFile, packageSourceText, /commonSource\}\/qml\/\*\.qml \$out\/src\/qml\//, "must merge the shared UI kit into each package's QML view directory");
requirePattern(packageSourceFile, packageSourceText, /qmllint[\s\S]*--json[\s\S]*\$out\/src\/qml\/\*\.qml[\s\S]*"import", "missing-type", "unresolved-type"[\s\S]*sys\.exit/, "must refuse a package whose view names a type the packaged QML directory cannot resolve");
for (const [pattern, message] of [
  [/QLocalSocket/, "must use Qt's Unix-domain local socket client"],
  [/lstat\s*\(/, "must inspect the socket without following symlinks"],
  [/geteuid\s*\(/, "must bind socket ownership to the effective user"],
  [/S_ISSOCK/, "must require an actual Unix socket"],
  [/0?600/, "must require owner-only socket mode 0600"],
  [/Content-Length/i, "must enforce bounded HTTP Content-Length framing"],
  [/QJsonDocument/, "must parse JSON through Qt's maintained JSON implementation"],
  [/waitForConnected/, "must bound connection readiness"],
]) {
  requirePattern(commonSourceFile, commonText, pattern, message);
}
requirePattern(commonHeader, commonHeaderText, /64\s*\*\s*1024|65536/, "must bound ordinary RPC messages to 64 KiB");
for (const [pattern, message] of [
  [/delivery_state_changed/, "must wait for Chat delivery state"],
  [/conversation_created/, "must bind one direct Chat conversation"],
  [/message_received/, "must consume Chat messages through push events"],
  [/send_message/, "must send gateway frames through E2EE Chat"],
  [/logos_chat_bind_session_v1/, "must pin the owner-local gateway session"],
  [/logos_chat_outbox_peek_v1/, "must read only the fixed gateway outbox"],
  [/logos_chat_outbox_ack_v1/, "must acknowledge only an accepted Chat send"],
  [/logos_chat_outbox_defer_v1/, "must prevent one unavailable Maker conversation from blocking the others"],
  [/logos_chat_ingest_v1/, "must submit inbound frames to the fixed gateway method"],
  [/logos_chat_reset_session_v1/, "must expose an owner-local recovery from an unintended peer binding"],
  [/delivery\.subscribe\s*\(/, "must subscribe to the signed Delivery offer topic"],
  [/delivery\.send\s*\(/, "must rebroadcast signed offer announcements through Delivery"],
  [/maker_offer_announcement_snapshot_v1/, "must obtain announcements from the Maker signer and durable store"],
  [/next_after_offer_id/, "must page Maker snapshots within the owner RPC response bound"],
  [/offerBroadcastCursor_/, "must continue bounded rebroadcast sweeps across timer cycles"],
  [/QScopedValueRollback/, "must prevent overlapping synchronous Maker rebroadcast loops"],
  [/kMaximumPendingOfferIngests/, "must bound deferred inbound Delivery work"],
  [/logos_offer_ingest_v1/, "must authenticate Delivery payloads in the Taker gateway"],
  [/logos_offer_list_v1/, "must browse the bounded live Delivery index"],
  [/logos_offer_select_v1/, "must resolve the signed Chat address without transcription"],
  [/QTimer::singleShot/, "must defer inbound processing out of the Chat event callback"],
]) {
  requirePattern(chatSource, chatContractText, pattern, message);
}
requirePattern(chatHeader, chatHeaderText, /chat\.init\s*\(/, "must initialise the generated Chat client");
// Basecamp 0.4.0 can refuse the backend's first chat_module.init, in the
// CallError or as the result's error; a refused init is tried again.
requirePattern(chatHeader, chatHeaderText, /chat\.init\(config, &error\)[\s\S]*?!error\.ok\(\)[\s\S]*?refusedResult\(result\.template getError<QString>\(\)\)\)[\s\S]*?InitOutcome::Refused/, "must read a refused Chat init as a refusal");
requirePattern(chatSource, chatText, /case InitOutcome::Refused:[\s\S]*?QTimer::singleShot\(kInitRetryMs[\s\S]*?tryInit\(attemptsLeft - 1\)/, "must try a refused Chat init again");
// Delivery 0.4.0 logs no peer id: the Maker's bridge logs the one
// getNodeInfo("PeerId") reports, and ui-e2e.sh's Logos transport dials it.
requirePattern(chatHeader, chatHeaderText, /delivery\.getNodeInfo\(QStringLiteral\("PeerId"\)\)/, "must read the Delivery node's peer id");
requirePattern(chatSource, chatText, /"LogosChatBridge:" << role_ << "Delivery node peer id" << deliveryPeer_/, "must log the Delivery node's peer id");
{
  const uiE2e = resolve(repositoryRoot, "deploy/scripts/ui-e2e.sh");
  requirePattern(uiE2e, read(uiE2e, "UI end-to-end script"), /LogosChatBridge: maker Delivery node peer id \\\(\[0-9A-Za-z\]\*\\\)/, "must read the peer id the Maker's bridge logs");
}
for (const role of ["maker", "taker"]) {
  const backend = resolve(basecampRoot, `${role}/src/lez_atomic_swap_${role}_backend.cpp`);
  requirePattern(backend, read(backend, `${role} desk backend`), /chat_->initialise<logos::CallError>\(/, "must give the Chat bridge the call error type");
}
for (const [pattern, message] of [
  [/QTcpSocket|QNetworkAccessManager|QWebSocket/, "must not add a direct web transport"],
  [/QProcess|\bsystem\s*\(|\bpopen\s*\(|\bexec[a-z]*\s*\(/, "must not spawn commands"],
  [/qDebug|std::cerr|fprintf\s*\(\s*stderr/, "must not log Chat or RPC payloads"],
]) {
  rejectPattern(chatSource, chatText, pattern, message);
}
requirePattern(
  commonHeader,
  commonHeaderText,
  /class\s+LocalJsonRpcClient/,
  "must expose one shared, non-QML local RPC client",
);
for (const [pattern, message] of [
  [/QTcpSocket|QNetworkAccessManager|QWebSocket/, "must not open TCP or web transports"],
  [/QProcess|\bsystem\s*\(|\bpopen\s*\(|\bexec[a-z]*\s*\(/, "must not spawn commands"],
  [/qDebug|std::cerr|fprintf\s*\(\s*stderr/, "must not log request or response payloads"],
]) {
  rejectPattern(commonSourceFile, commonText, pattern, message);
}

for (const pkg of packages) {
  const root = resolve(basecampRoot, pkg.directory);
  const metadataFile = resolve(root, "metadata.json");
  const metadata = parseJson(metadataFile, "package metadata");
  if (metadata !== null) {
    const expected = {
      name: pkg.name,
      display_name: pkg.displayName,
      version: "0.5.0",
      type: "ui_qml",
      category: "finance",
      interface: "universal",
      main: pkg.main,
      view: "qml/Main.qml",
      icon: pkg.icon,
    };
    for (const [key, value] of Object.entries(expected)) {
      if (metadata[key] !== value) report(metadataFile, `${key} must equal ${JSON.stringify(value)}`);
    }
    // Chat, its Delivery runtime, the LEZ wallet (lez_core), in which the desk
    // hosts its role's LEZ signer (common/lez_role_signer.h), lez_swap_node,
    // which runs the role's Node (common/lez_role_node.h), and the role's own
    // Node package (lez_<role>_node), which carries that Node — nothing else,
    // and never the other role's Node package.
    const nodePackage = `lez_${pkg.directory}_node`;
    if (
      JSON.stringify(metadata.dependencies) !==
      JSON.stringify(["chat_module", "delivery_module", "lez_core", "lez_swap_node", nodePackage])
    ) {
      report(metadataFile, `must grant only the pinned Chat module, its Delivery runtime, the LEZ wallet module, the swap node module and ${nodePackage}`);
    }
    for (const [module, what] of [
      ["lez_core", "the LEZ wallet's"],
      ["lez_swap_node", "the swap node module's"],
      [nodePackage, "the role Node package's"],
    ]) {
      if (
        metadata.dependency_overrides?.[module]?.file !== `deps/${module}.lidl` ||
        metadata.dependency_overrides?.[module]?.input !== undefined
      ) {
        report(metadataFile, `must take ${what} API from the committed common/deps/${module}.lidl`);
      }
    }
    // Delivery is a universal module: the builder takes its API from the
    // delivery_module input itself (Chat v0.4.0 no longer ships a copy).
    if (metadata.dependency_overrides?.delivery_module !== undefined) {
      report(metadataFile, "must take Delivery's API from the delivery_module input, not an override");
    }
    if (typeof metadata.description !== "string" || metadata.description.length < 40) {
      report(metadataFile, "must provide a meaningful user-facing description");
    }
    if (metadata.codegen?.rep !== `src/${pkg.name}.rep`) {
      report(metadataFile, "must select the role-specific typed QtRO interface");
    }
  }

  const cmakeFile = resolve(root, "CMakeLists.txt");
  const cmake = read(cmakeFile, "package CMake definition");
  for (const [pattern, message] of [
    [/logos_module\s*\(/, "must use the official logos_module builder"],
    [/REP_FILE/, "must generate a typed QtRO boundary"],
    [/LocalJsonRpcClient|local_json_rpc_client/, "must compile the shared local-RPC client"],
    [/LogosChatBridge|logos_chat_bridge/, "must compile the shared Chat gateway bridge"],
    [/Qt\$\{QT_VERSION_MAJOR\}::Network|Qt6::Network/, "must explicitly link Qt Network for QLocalSocket"],
  ]) {
    requirePattern(cmakeFile, cmake, pattern, message);
  }

  const repFile = resolve(root, `src/${pkg.name}.rep`);
  const rep = read(repFile, "typed QtRO interface");
  for (const slot of pkg.slots) {
    requirePattern(
      repFile,
      rep,
      new RegExp(`\\bSLOT\\s*\\([^\\n]*\\b${slot}\\s*\\(`),
      `missing typed ${slot} slot`,
    );
  }
  rejectPattern(
    repFile,
    rep,
    /\b(?:call|invoke|request|execute|run)(?:Json|Rpc|Method|Command)?\s*\(\s*QString\s+(?:method|command|path)/i,
    "must not expose a generic method, command, or path",
  );
  rejectPattern(repFile, rep, /(?:private|secret|seed|mnemonic|keyPath|receiptPath)/i, "must not expose private custody");

  const backendHeader = resolve(root, `src/${pkg.name}_backend.h`);
  const backendSource = resolve(root, `src/${pkg.name}_backend.cpp`);
  const header = read(backendHeader, "role backend header");
  const source = read(backendSource, "role backend implementation");
  requirePattern(
    backendHeader,
    header,
    /SimpleSource[\s\S]*LogosModuleContext/,
    "must inherit the generated QtRO source and LogosModuleContext (its backend is a core module)",
  );
  // Basecamp 0.4.0 can refuse a module backend's first calls while it
  // registers the backend's token: the signer and Node start is tried again.
  requirePattern(backendSource, source,
    /void \w+::startRole\(\)[\s\S]*?signerStarted_ = lez_role_signer::start[\s\S]*?nodeStarted_ = lez_role_node::start[\s\S]*?QTimer::singleShot\(2000, this, \[this\] \{ startRole\(\); \}\)/,
    "must try the signer and Node start again when a call is refused");
  requirePattern(backendSource, source, /modules\(\)\.chat_module/, "must use the generated Chat module wrapper");
  requirePattern(backendSource, source, /modules\(\)\.delivery_module/, "must use the generated Delivery module wrapper");
  requirePattern(
    backendSource,
    source,
    new RegExp(`qEnvironmentVariable\\s*\\(\\s*"${pkg.environment}"\\s*\\)`),
    `must read only the fixed ${pkg.environment} endpoint`,
  );
  // The desk's market actions delegate through the shared Node-market
  // adapter compiled into the same process-isolated backend, so fixed RPC
  // method names may live there rather than in the role source itself.
  const delegatingSource = `${source ?? ""}\n${marketText ?? ""}`;
  for (const method of pkg.methods) {
    requirePattern(
      backendSource,
      delegatingSource,
      new RegExp(`["']${method}["']`),
      `must delegate through fixed RPC method ${method}`,
    );
  }
  if (pkg.directory === "taker") {
    requirePattern(
      backendSource,
      source,
      /logos_offer_announcement_base64/,
      "must carry the exact signed Delivery proof into Taker admission",
    );
    requirePattern(
      backendSource,
      source,
      /selectOffer\s*\(\s*makerIdentity\s*,\s*offerId\s*\)/,
      "must refresh the short-lived signed proof when the user confirms initiation",
    );
    requirePattern(
      backendSource,
      source,
      /offer_unavailable/,
      "must fail closed when the live selected proof cannot be refreshed",
    );
    rejectPattern(
      backendSource,
      source,
      /taker_offer_list_v1/,
      "must not use the filesystem offer index for Basecamp discovery",
    );
  }
  for (const [pattern, message] of [
    [/QProcess|\bsystem\s*\(|\bpopen\s*\(|\bexec[a-z]*\s*\(/, "must not spawn commands"],
    [/QTcpSocket|QNetworkAccessManager|QWebSocket/, "must not open non-local transports"],
    [/qDebug|std::cerr|fprintf\s*\(\s*stderr/, "must not log UI or RPC payloads"],
  ]) {
    rejectPattern(backendSource, source, pattern, message);
  }

  // The view is Main.qml plus the shared UI kit the flake copies next to it.
  const qmlFile = resolve(root, "src/qml/Main.qml");
  const qml = `${read(qmlFile, "QML view") ?? ""}\n${kitText}`;
  requirePattern(
    qmlFile,
    qml,
    new RegExp(`logos\\.module\\(\\s*"${pkg.name}"\\s*\\)`),
    "must connect to its own typed process-isolated backend",
  );
  requirePattern(qmlFile, qml, /logos\.watch\s*\(/, "must observe typed QtRO slot completion");

  // #91: the connection state must follow Node traffic, never view readiness.
  for (const [pattern, message] of [
    [/property string nodeLink: "checking"/, "must start with the Node channel unresolved"],
    [/function linkUp\(\)[\s\S]{0,200}?nodeLink = "up"/, "must mark the Node channel up only in linkUp()"],
    [/function linkDown\(reason\)[\s\S]{0,400}?nodeLink = "down"[\s\S]{0,300}?statusTitle = "Node unavailable"/, "must report an unreachable Node on the status strip"],
    [/function backendLoaded\(\)[\s\S]{0,400}?nodeLink = "checking"/, "must treat a loaded backend as unresolved, not connected"],
    [/root\.linkUp\(\)/, "must confirm the Node channel from a reply"],
    [/root\.linkDown\(error\)/, "must break the Node channel on a transport failure"],
    // The background poll is the only caller while a healthy desk sits idle,
    // so its failure path must report without asking whether it was silent.
    [/btcMarketReads = Math\.max\(0, root\.btcMarketReads - 1\)\s*\n\s*if \(!silent\) root\.output[^\n]*\n(\s*\/\/[^\n]*\n)*\s*root\.linkDown\(error\)/, "must report a failed background market poll"],
  ]) {
    requirePattern(qmlFile, qml, pattern, message);
  }
  for (const [pattern, message] of [
    [/function backendLoaded\(\)[^}]*statusMode = "success"/, "must not claim a connection because the view loaded"],
    [/function backendLoaded\(\)[^}]*statusTitle = "Node connected"/, "must not announce a connected Node before one replies"],
  ]) {
    rejectPattern(qmlFile, qml, pattern, message);
  }
  for (const objectName of pkg.objects) {
    requirePattern(
      qmlFile,
      qml,
      new RegExp(`objectName\\s*:\\s*"${objectName}"`),
      `missing actor-test objectName ${objectName}`,
    );
  }
  if (pkg.directory === "taker") {
    requirePattern(
      qmlFile,
      qml,
      /"taker-ui-initiate-"\s*\+\s*envelopeDigest\.text\.slice\(0,\s*32\)/,
      "must derive a stable replay id within the 64-byte RequestId bound",
    );
  }
  for (const [pattern, message] of [
    [/XMLHttpRequest|WebSocket|QtWebSockets|QtNetwork/, "must not open transport from QML"],
    [/LocalStorage|Settings\s*\{|Qt\.labs\.settings/, "must not persist authority in QML"],
    [/FileDialog|FolderDialog|QProcess|private[_ -]?key|seed phrase|mnemonic/i, "must not expose custody or arbitrary paths"],
  ]) {
    rejectPattern(qmlFile, qml, pattern, message);
  }

  read(resolve(root, pkg.icon), "local package icon");
  const uiTests = read(resolve(root, "tests/ui-tests.mjs"), "official Qt MCP UI tests");
  requirePattern(
    resolve(root, "tests/ui-tests.mjs"),
    uiTests,
    /test\s*\(/,
    "must ship at least one official-framework UI test",
  );
}

// A call Basecamp refused answers its type's default (0, ""), which reads as
// success: the role desks' signer and Node starts check each call's error.
{
  const signerFile = resolve(basecampRoot, "common/lez_role_signer.h");
  const signer = read(signerFile, "role signer start");
  for (const name of ["openError", "importError", "serveError"]) {
    requirePattern(signerFile, signer, new RegExp(`&${name}\\)[\\s\\S]*?if \\(!${name}\\.ok\\(\\)\\)`), `must check the ${name} of its call`);
  }
  for (const [file, names] of [
    ["common/lez_network_host.h", ["error"]],
    ["common/lez_zcash_host.h", ["configureError", "startError"]],
  ]) {
    const hostFile = resolve(basecampRoot, file);
    const host = read(hostFile, "desk host start");
    for (const name of names) {
      requirePattern(hostFile, host, new RegExp(`&${name}\\)[\\s\\S]*?!${name}\\.ok\\(\\)`), `must check the ${name} of its call`);
    }
  }
  // ... and a LogosResult call can carry the refusal as its result's error
  // ("token not recognized"), which is a refusal too
  for (const [file, pattern] of [
    ["common/lez_zcash_host.h", /!configured\.success && refusedResult\([\s\S]*?!started\.success && refusedResult\(/],
    ["common/lez_network_host.h", /!result\.success && result\.template getError<QString>\(\)\.contains\(QLatin1String\("token not recognized"\)\)/],
  ]) {
    const hostFile = resolve(basecampRoot, file);
    requirePattern(hostFile, read(hostFile, "desk host start"), pattern, "must read a refusal carried in a call's result as a refusal");
  }
  for (const [file, fn] of [["network/src/lez_network_backend.cpp", "LezNetworkBackend"], ["zcash/src/lez_zcash_node_backend.cpp", "LezZcashNodeBackend"]]) {
    const backendFile = resolve(basecampRoot, file);
    requirePattern(backendFile, read(backendFile, "desk backend"),
      new RegExp(`void ${fn}::startNode\\(\\)[\\s\\S]*?&refused\\);[\\s\\S]*?QTimer::singleShot\\(2000, this, \\[this\\] \\{ startNode\\(\\); \\}\\)`),
      "must start its node again when a call is refused");
  }
  const swapNodeFile = resolve(repositoryRoot, "modules/lez-swap-node/src/lez_swap_node_impl.cpp");
  requirePattern(swapNodeFile, read(swapNodeFile, "swap node signer"),
    /sign_public_transaction_message\(account, message, &error\)[\s\S]*?answer->set_value\(error\.ok\(\) \? signature : std::string\(\)\)/,
    "must answer a refused signing call as unsigned, never with its default");
  const nodeFile = resolve(basecampRoot, "common/lez_role_node.h");
  const node = read(nodeFile, "role Node start");
  for (const name of ["launcherError", "startError"]) {
    requirePattern(nodeFile, node, new RegExp(`&${name}\\)[\\s\\S]*?if \\(!${name}\\.ok\\(\\)\\) return false`), `must check the ${name} of its call`);
  }
}

// Every desk, the two role desks and the LEZ Network and Zcash Node desks:
// Basecamp 0.4.0 starts an installed app's backend only as the core module
// `<desk>_backend` ("backend": "module", ADR 0227), and the package builder
// refuses an icon that is not a 256x256 PNG (logos-package spec, icon contract).
for (const directory of ["maker", "taker", "network", "zcash"]) {
  const metadataFile = resolve(basecampRoot, directory, "metadata.json");
  const metadata = parseJson(metadataFile, "desk metadata");
  if (metadata === null) continue;
  if (metadata.backend !== "module") report(metadataFile, 'must run its backend as a core module ("backend": "module")');
  const header = read(resolve(basecampRoot, directory, `src/${metadata.name}_backend.h`), "desk backend header");
  requirePattern(resolve(basecampRoot, directory, `src/${metadata.name}_backend.h`), header,
    /public LogosModuleContext/, "must derive LogosModuleContext, the context of a core module");
  rejectPattern(resolve(basecampRoot, directory, `src/${metadata.name}_backend.h`), header,
    /LogosUiPluginContext/, "must not derive LogosUiPluginContext (ui-host's context)");
  const iconFile = resolve(basecampRoot, directory, metadata.icon ?? "");
  try {
    const fd = openSync(iconFile, "r");
    const head = Buffer.alloc(24);
    readSync(fd, head, 0, 24, 0);
    closeSync(fd);
    const png = head.subarray(0, 8).equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
    if (!png || head.readUInt32BE(16) !== 256 || head.readUInt32BE(20) !== 256) {
      report(iconFile, "the desk icon must be a 256x256 PNG");
    }
  } catch (error) {
    report(iconFile, `the desk icon is unavailable (${error.code ?? error.message})`);
  }
}

// The role modules Basecamp loads beside the desks (lez_swap_node,
// lez_<role>_node) are built by the same builder, so they speak the
// protocol Basecamp 0.4.0 speaks.
for (const module of ["lez-swap-node", "lez-maker-node", "lez-taker-node"]) {
  const flakeFile = resolve(repositoryRoot, "modules", module, "flake.nix");
  requirePattern(flakeFile, read(flakeFile, "role module flake"),
    new RegExp(`logos-module-builder\\.url\\s*=\\s*"github:logos-co\\/logos-module-builder\\/${builderCommit}"`),
    "must pin the module builder the desks are built with");
  const moduleLock = parseJson(resolve(repositoryRoot, "modules", module, "flake.lock"), "role module flake lock");
  const name = moduleLock?.nodes?.[moduleLock?.root]?.inputs?.["logos-module-builder"];
  if (moduleLock?.nodes?.[name]?.locked?.rev !== builderCommit) {
    report(resolve(repositoryRoot, "modules", module, "flake.lock"), "must lock the module builder the desks are built with");
  }
}

read(resolve(basecampRoot, "README.md"), "Basecamp package build and operator guide");
const packageFile = resolve(repositoryRoot, "package.json");
const packageManifest = parseJson(packageFile, "root package manifest");
if (
  packageManifest?.scripts?.["test:m6:basecamp:integration"] !==
  "./scripts/test-m6-basecamp-integration.sh"
) {
  report(packageFile, "must expose the Maker and Taker Basecamp integration runner");
}
const integrationRunnerFile = resolve(repositoryRoot, "scripts/test-m6-basecamp-integration.sh");
const integrationRunner = read(integrationRunnerFile, "Basecamp integration runner");
try {
  if ((statSync(integrationRunnerFile).mode & 0o111) === 0) {
    report(integrationRunnerFile, "Basecamp integration runner must be executable");
  }
} catch {}
for (const [pattern, message] of [
  [/checks\.\$\{system\}\.lez-maker-ui/, "must build the Maker check"],
  [/checks\.\$\{system\}\.lez-taker-ui/, "must build the Taker check"],
  [/static\.crates\.io/, "must repair retired pinned crate endpoints from the immutable archive"],
  [/nix[^\n]*build[^\n]*\"\$maker\" \"\$taker\"/, "must realize both role checks in one invocation"],
]) {
  requirePattern(integrationRunnerFile, integrationRunner, pattern, message);
}
const productTestFile = resolve(basecampRoot, "tests/basecamp-role-product.mjs");
const productTest = read(productTestFile, "official Basecamp product test");
requirePattern(
  productTestFile,
  productTest,
  /gatewayRpc\(\s*"logos_offer_ingest_v1"/,
  "must seed the live Delivery index before exercising prepared Taker initiation",
);
requirePattern(
  productTestFile,
  productTest,
  /logos_offer_announcement_base64/,
  "must carry the exact short-lived signed announcement in the Taker fixture",
);
requirePattern(
  productTestFile,
  productTest,
  /expectService\s*&&\s*!takerFixture/,
  "must not silently skip the prepared Taker discovery journey",
);
requirePattern(
  productTestFile,
  productTest,
  /gatewayRpc\(\s*"logos_offer_list_v1"/,
  "must prove the exact fixture was projected by the live index",
);
requirePattern(
  productTestFile,
  productTest,
  /request\.setTimeout\(/,
  "must bound direct gateway calls made by the product harness",
);

// The LEZ Network desk (network/): not a swap desk; it only hosts the LEZ
// network's Bedrock node in a Basecamp, so it may call that module — through
// the committed interface file — and nothing else.
{
  const metadataFile = resolve(basecampRoot, "network/metadata.json");
  const metadata = parseJson(metadataFile, "LEZ Network desk metadata");
  if (metadata !== null) {
    if (metadata.name !== "lez_network" || metadata.type !== "ui_qml" || metadata.interface !== "universal") {
      report(metadataFile, "must be the universal ui_qml package lez_network");
    }
    // The LEZ indexer runs beside this Basecamp (no Logos indexer module
    // targets LEZ v0.4.x): the desk hosts the Bedrock node only.
    if (JSON.stringify(metadata.dependencies) !== JSON.stringify(["blockchain_module"])) {
      report(metadataFile, "must grant only the LEZ network node module");
    }
    for (const module of ["blockchain_module"]) {
      if (
        metadata.dependency_overrides?.[module]?.file !== `deps/${module}.lidl` ||
        metadata.dependency_overrides?.[module]?.input !== undefined
      ) {
        report(metadataFile, `must take ${module}'s API from the committed common/deps/${module}.lidl`);
      }
    }
  }
}

// Issue #147: Logos's chat_module 0.2.2 declared a bare delivery_module, so an
// install of a desk that required it also planned the newest Delivery, and the
// catalog published its own cut of Chat with Delivery pinned. chat_module 0.4.0,
// the Chat the desks are built against (apps/basecamp/flake.lock), declares
// delivery_module with a version: the catalog publishes no Chat, and its set
// takes Logos's release asset, pinned by sha256, only to set the desks'
// requirements of Chat and Delivery (deploy/scripts/fetch-chat-module.sh).
{
  const chatPackageFile = resolve(repositoryRoot, "deploy/scripts/fetch-chat-module.sh");
  const chatPackage = read(chatPackageFile, "catalog Chat module script");
  if (chatPackage !== null) {
    const value = (name) => chatPackage.match(new RegExp(`^readonly ${name}=(\\S+)$`, "m"))?.[1];
    const lock = JSON.parse(readFileSync(resolve(repositoryRoot, "apps/basecamp/flake.lock"), "utf8"));
    const chatRef = lock.nodes[lock.nodes[lock.root].inputs.chat_module]?.original?.ref;
    if (`v${value("CHAT_MODULE_VERSION")}` !== chatRef) {
      report(chatPackageFile, `must take the Chat release the desks are built against (apps/basecamp/flake.lock pins ${chatRef})`);
    }
    if (!/^[0-9a-f]{64}$/.test(value("CHAT_MODULE_SHA256") ?? "")) {
      report(chatPackageFile, "must pin the Chat release asset by sha256");
    }
    requirePattern(chatPackageFile, chatPackage, /releases\/download\/chat_module-v\$CHAT_MODULE_VERSION\//, "must fetch the official release asset");
  }
  const workflowFile = resolve(repositoryRoot, ".github/workflows/release-packages.yml");
  const workflow = read(workflowFile, "catalog package workflow");
  requirePattern(workflowFile, workflow, /deploy\/scripts\/fetch-chat-module\.sh --out "\$RUNNER_TEMP\/chat_module\.lgx"/, "must take Logos's released Chat module");
  requirePattern(workflowFile, workflow, /pin-package-dependencies\.sh --out _pinned[^\n]*\\\n[^\n]*"\$RUNNER_TEMP\/chat_module\.lgx"/, "must pin the desks to the Chat they are built against");
  rejectPattern(workflowFile, workflow, /one chat_module /, "must not publish the Chat module built from its flake");
  rejectPattern(workflowFile, workflow, /for name in lez_atomic_swap_maker [a-z_ ]*chat_module/, "must not publish Logos's Chat release in the catalog");
  const pinFile = resolve(repositoryRoot, "deploy/scripts/pin-package-dependencies.sh");
  const pinScript = read(pinFile, "dependency pinning script");
  requirePattern(pinFile, pinScript, /return version if name in OURS(?: \| UNRELEASED)? or "-" in version/, "must require every pre-release (patched build) and every unreleased upstream build exactly");
  requirePattern(pinFile, pinScript, /is required in more than one way in the set/, "must refuse two requirements of one name in the set");
}

if (errors.length > 0) {
  process.stderr.write(
    `M6 Basecamp package contract: RED (${errors.length} defect${errors.length === 1 ? "" : "s"})\n`,
  );
  for (const error of errors.sort()) process.stderr.write(`- ${error}\n`);
  process.exitCode = 1;
} else {
  process.stdout.write(
    "M6 Basecamp package contract: GREEN (2 ui_qml swap packages and the LEZ Network desk, 19 typed slots, pinned E2EE Chat plus signed Delivery discovery, the desks pinned to the Chat 0.4.0 release)\n",
  );
}
