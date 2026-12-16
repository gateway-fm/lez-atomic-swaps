// How the explorer reads a LEZ v0.4.1 transaction and its receipt, as the
// indexer's JSON-RPC returns them (lez/indexer/service/protocol in LEZ v0.4.1):
//   Transaction = {"Public": PublicTransaction} | {"PrivacyPreserving": ...}
//   PublicTransaction = {hash, message: {public_context: {actors: [{actor:
//     {account_id, program_account_id}, authority}], ...}, root: {to: Actor,
//     message: [bytes]}, fee: {payer, gas_limit, tip, max_fee} | null,
//     nonces: [[account_id, nonce]], admission_evidence}, witness_set:
//     {entries: [{auth_data, next}], proof}}
//   TransactionReceipt = {success, fee: {gas_exec, gas_stor, fee_base, tip, refund}}
// A block's body carries `receipts` parallel to its `transactions`. A
// transaction whose action failed is included with success false and is
// charged its fee. Loaded by the page and, for the tests, by Node.
(function (root) {
  const NATIVE = "11111111111111111111111111111111";

  function kind(tx) {
    if (tx == null || typeof tx !== "object") return null;
    if (tx.Public) return "Public";
    if (tx.PrivacyPreserving) return "PrivacyPreserving";
    return null;
  }

  function inner(tx) {
    const k = kind(tx);
    return k ? tx[k] : null;
  }

  function hash(tx) {
    return inner(tx)?.hash ?? null;
  }

  function actorText(actor) {
    if (!actor) return "—";
    const program = actor.program_account_id === NATIVE ? "native balance" : `program ${actor.program_account_id}`;
    return `${actor.account_id} · ${program}`;
  }

  // The root call: the actor the transaction's message is delivered to.
  function rootCall(tx) {
    const message = inner(tx)?.message;
    return message?.root ?? message?.public_root ?? null;
  }

  function actors(tx) {
    return inner(tx)?.message?.public_context?.actors ?? [];
  }

  function result(receipt) {
    if (receipt == null) return "—";
    return receipt.success ? "succeeded" : "reverted (fee charged)";
  }

  function feePaid(receipt) {
    if (receipt?.fee == null) return null;
    return (BigInt(receipt.fee.fee_base) + BigInt(receipt.fee.tip)).toString();
  }

  // The rows of the transaction view.
  function summary(tx, receipt) {
    const k = kind(tx);
    const body = inner(tx);
    if (!body) return null;
    const message = body.message ?? {};
    const call = rootCall(tx);
    const fee = message.fee;
    const rows = [
      ["Transaction", body.hash],
      ["Kind", k === "Public" ? "public" : "privacy-preserving"],
      ["Result", result(receipt)],
      ["Called", actorText(call?.to)],
      ["Message", call ? `${(call.message ?? []).length} bytes` : "—"],
      ["Actors declared", actors(tx).length],
      ["Signers", actors(tx).filter((entry) => entry.authority === "Signer").length],
      ["Nonces", (message.nonces ?? []).map(([account, nonce]) => `${account}: ${nonce}`).join(", ") || "—"],
      ["Fee payer", fee?.payer ?? "—"],
      ["Gas limit", fee?.gas_limit ?? "—"],
      ["Max fee", fee?.max_fee ?? "—"],
      ["Witness entries", body.witness_set?.entries?.length ?? 0],
      ["Proof", body.witness_set?.proof == null ? "none" : "attached"],
    ];
    if (receipt?.fee) {
      rows.push(["Gas used", `${receipt.fee.gas_exec} execution, ${receipt.fee.gas_stor} storage`]);
      rows.push(["Fee paid", feePaid(receipt)]);
      rows.push(["Refunded", receipt.fee.refund]);
    }
    return rows;
  }

  // One row of a block's transaction table; receipt is body.receipts[i].
  function blockRow(tx, receipt) {
    const call = rootCall(tx);
    return {
      hash: hash(tx),
      kind: kind(tx) ?? "?",
      called: call?.to?.account_id ?? null,
      actors: actors(tx).length,
      result: result(receipt),
    };
  }

  const api = { kind, inner, hash, rootCall, actors, result, feePaid, summary, blockRow, actorText };
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.LezTx = api;
})(typeof globalThis === "object" ? globalThis : this);
