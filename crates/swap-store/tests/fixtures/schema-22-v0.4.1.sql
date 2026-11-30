-- A swap store as lez-swap-store v0.4.1 creates it (schema 22): a saved Zcash swap
-- and a prepared public effect, written by that version's own code and dumped with
-- sqlite3 .dump. The upgrade test loads it and opens it with the current store.
PRAGMA foreign_keys=OFF;
BEGIN TRANSACTION;
CREATE TABLE swaps (
            id             TEXT PRIMARY KEY NOT NULL,
            schema_version INTEGER NOT NULL,
            state_json     TEXT NOT NULL,
            revision       INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0)
        ) STRICT;
INSERT INTO swaps VALUES('v041-zec-swap',1,'{"id":"v041-zec-swap","pair":"Zcash","direction":"TakerSellsForeign","confirmation_policy":2,"maker_confirmation_policy":1,"recovery_schedule":{"maker_trigger":{"Deadline":{"chain":"Lez","basis":"BlockHeight","value":100}},"taker_refund":{"chain":"Zcash","basis":"BlockHeight","value":120},"safety":{"earlier_chain":"Lez","later_chain":"Zcash","earlier_refund_latest":1000,"later_refund_earliest":1200,"required_margin":100}},"phase":"Offered","taker_funding_confirmed":false,"maker_funding_confirmed":false,"taker_lock_transaction_id":null,"maker_lock_transaction_id":null,"claim_evidence":null,"revealing_claim_transaction_id":null,"followup_claim_transaction_id":null,"taker_refund_event_transaction_id":null,"maker_recovery_transaction_id":null}',0);
CREATE TABLE chain_events (
            sequence           INTEGER PRIMARY KEY AUTOINCREMENT,
            swap_id            TEXT NOT NULL REFERENCES swaps(id) ON DELETE CASCADE,
            aggregate_revision INTEGER NOT NULL CHECK (aggregate_revision > 0),
            chain              TEXT NOT NULL CHECK (chain = 'zcash'),
            funded_by          TEXT NOT NULL CHECK (funded_by IN ('maker', 'taker')),
            event_kind         TEXT NOT NULL CHECK (event_kind = 'observation'),
            payload_version    INTEGER NOT NULL,
            payload_json       TEXT NOT NULL,
            UNIQUE (swap_id, aggregate_revision)
        ) STRICT;
CREATE TABLE zcash_swap_bindings (
            swap_id         TEXT PRIMARY KEY NOT NULL REFERENCES swaps(id) ON DELETE CASCADE,
            payload_version INTEGER NOT NULL,
            payload_json    TEXT NOT NULL
        ) STRICT;
CREATE TABLE operator_alert_outbox (
            alert_sequence     INTEGER PRIMARY KEY AUTOINCREMENT,
            swap_id            TEXT NOT NULL,
            aggregate_revision INTEGER NOT NULL CHECK (aggregate_revision > 0),
            alert_kind         TEXT NOT NULL CHECK (
                alert_kind IN ('zcash_replacement_conflict', 'zcash_terminal_reorg')
            ),
            severity           TEXT NOT NULL CHECK (severity IN ('warning', 'critical')),
            payload_version    INTEGER NOT NULL,
            payload_json       TEXT NOT NULL,
            acknowledged       INTEGER NOT NULL DEFAULT 0 CHECK (acknowledged IN (0, 1)),
            UNIQUE (swap_id, aggregate_revision, alert_kind),
            FOREIGN KEY (swap_id, aggregate_revision)
                REFERENCES chain_events(swap_id, aggregate_revision) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE operator_terminal_projections (
            swap_id          TEXT PRIMARY KEY NOT NULL REFERENCES swaps(id) ON DELETE CASCADE,
            kind             TEXT NOT NULL CHECK (kind = 'zec_maker_actor'),
            payload_version  INTEGER NOT NULL,
            agreement_sha256 BLOB NOT NULL CHECK (length(agreement_sha256) = 32),
            source_role      TEXT NOT NULL CHECK (source_role = 'maker'),
            source_revision  INTEGER NOT NULL CHECK (source_revision > 0),
            terminal_phase   TEXT NOT NULL CHECK (terminal_phase IN ('completed', 'refunded')),
            state_json       TEXT NOT NULL
        ) STRICT;
CREATE TABLE maker_pair_configurations (
             pair               TEXT NOT NULL CHECK (pair IN ('bitcoin', 'monero', 'zcash')),
             direction          TEXT NOT NULL CHECK (
                 direction IN ('taker_sells_foreign', 'taker_sells_lez')
             ),
             payload_version    INTEGER NOT NULL CHECK (payload_version > 0),
             payload_json       TEXT NOT NULL,
             revision           INTEGER NOT NULL CHECK (revision > 0),
             updated_request_id TEXT NOT NULL,
             PRIMARY KEY (pair, direction),
             CHECK (pair != 'monero' OR direction = 'taker_sells_lez')
         ) STRICT;
CREATE TABLE maker_local_prices (
             pair               TEXT NOT NULL CHECK (pair IN ('bitcoin', 'monero', 'zcash')),
             direction          TEXT NOT NULL CHECK (
                 direction IN ('taker_sells_foreign', 'taker_sells_lez')
             ),
             payload_version    INTEGER NOT NULL CHECK (payload_version > 0),
             payload_json       TEXT NOT NULL,
             revision           INTEGER NOT NULL CHECK (revision > 0),
             updated_request_id TEXT NOT NULL,
             PRIMARY KEY (pair, direction),
             FOREIGN KEY (pair, direction)
                 REFERENCES maker_pair_configurations(pair, direction) ON DELETE RESTRICT,
             CHECK (pair != 'monero' OR direction = 'taker_sells_lez')
         ) STRICT;
CREATE TABLE maker_application_mutations (
             sequence                INTEGER PRIMARY KEY AUTOINCREMENT,
             request_id              TEXT NOT NULL UNIQUE,
             operation               TEXT NOT NULL CHECK (
                 operation IN ('pair_configure', 'local_price_set', 'local_route_save', 'offer_publish', 'offer_publish_at_revisions_v1', 'offer_reserve', 'offer_consume', 'offer_withdraw', 'btc_negotiation_stage', 'btc_negotiation_complete', 'zec_negotiation_stage', 'zec_negotiation_complete', 'xmr_negotiation_stage', 'xmr_negotiation_complete', 'actor_action_request')
             ),
             request_payload_version INTEGER NOT NULL CHECK (request_payload_version = 1),
             request_json            TEXT NOT NULL,
             result_json             TEXT NOT NULL
         ) STRICT;
CREATE TABLE maker_actor_processes (
            swap_id              TEXT PRIMARY KEY NOT NULL REFERENCES swaps(id) ON DELETE CASCADE,
            actor_kind           TEXT NOT NULL CHECK (actor_kind IN ('bitcoin', 'monero', 'zcash')),
            manifest_version     INTEGER NOT NULL CHECK (manifest_version = 1),
            manifest_path        TEXT NOT NULL UNIQUE,
            manifest_sha256      BLOB NOT NULL CHECK (length(manifest_sha256) = 32),
            actor_program_path   TEXT NOT NULL,
            actor_program_sha256 BLOB NOT NULL CHECK (length(actor_program_sha256) = 32),
            state_db_path        TEXT NOT NULL UNIQUE,
            desired_state        TEXT NOT NULL CHECK (desired_state IN ('running', 'stopped')),
            schedule_state       TEXT NOT NULL CHECK (
                schedule_state IN ('queued', 'leased', 'backoff', 'terminal', 'failed')
            ),
            next_attempt_at      INTEGER NOT NULL CHECK (next_attempt_at >= 0),
            lease_generation     INTEGER NOT NULL DEFAULT 0 CHECK (lease_generation >= 0),
            lease_owner          BLOB CHECK (lease_owner IS NULL OR length(lease_owner) = 16),
            leased_at            INTEGER CHECK (leased_at IS NULL OR leased_at >= 0),
            child_pid            INTEGER CHECK (child_pid IS NULL OR child_pid > 0),
            child_start_ticks    INTEGER CHECK (child_start_ticks IS NULL OR child_start_ticks > 0),
            attempt_count        INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
            last_failure_class   TEXT,
            created_at           INTEGER NOT NULL CHECK (created_at >= 0),
            updated_at           INTEGER NOT NULL CHECK (updated_at >= created_at),
            CHECK ((child_pid IS NULL) = (child_start_ticks IS NULL)),
            CHECK (
                (schedule_state = 'leased' AND lease_owner IS NOT NULL AND leased_at IS NOT NULL)
                OR (schedule_state != 'leased' AND lease_owner IS NULL AND leased_at IS NULL
                    AND child_pid IS NULL AND child_start_ticks IS NULL)
            )
        ) STRICT;
CREATE TABLE maker_actor_manual_actions (
            sequence                   INTEGER PRIMARY KEY AUTOINCREMENT,
            request_id                 TEXT NOT NULL UNIQUE,
            swap_id                    TEXT NOT NULL REFERENCES maker_actor_processes(swap_id)
                                           ON DELETE CASCADE,
            action                     TEXT NOT NULL CHECK (action IN ('claim', 'refund')),
            state                      TEXT NOT NULL CHECK (
                                           state IN ('queued', 'leased', 'completed', 'failed')
                                       ),
            requested_after_generation INTEGER NOT NULL CHECK (requested_after_generation >= 0),
            lease_owner                BLOB CHECK (
                                           lease_owner IS NULL OR length(lease_owner) = 16
                                       ),
            lease_generation           INTEGER CHECK (
                                           lease_generation IS NULL OR lease_generation > 0
                                       ),
            created_at                 INTEGER NOT NULL CHECK (created_at >= 0),
            updated_at                 INTEGER NOT NULL CHECK (updated_at >= created_at),
            CHECK (
                (state = 'leased' AND lease_owner IS NOT NULL AND lease_generation IS NOT NULL)
                OR (state != 'leased' AND lease_owner IS NULL AND lease_generation IS NULL)
            )
        ) STRICT;
CREATE TABLE maker_actor_progress (
            swap_id           TEXT PRIMARY KEY NOT NULL REFERENCES maker_actor_processes(swap_id)
                                  ON DELETE CASCADE,
            payload_version   INTEGER NOT NULL CHECK (payload_version = 1),
            actor_kind        TEXT NOT NULL CHECK (actor_kind IN ('bitcoin', 'monero', 'zcash')),
            source_generation INTEGER NOT NULL CHECK (source_generation > 0),
            payload_json      TEXT NOT NULL,
            observed_at       INTEGER NOT NULL CHECK (observed_at >= 0)
        ) STRICT;
CREATE TABLE maker_offers (
             offer_id                    TEXT PRIMARY KEY NOT NULL,
             pair                        TEXT NOT NULL CHECK (pair IN ('bitcoin', 'monero', 'zcash')),
             direction                   TEXT NOT NULL CHECK (direction IN ('taker_sells_foreign', 'taker_sells_lez')),
             payload_version             INTEGER NOT NULL CHECK (payload_version = 1),
             payload_json                TEXT NOT NULL,
             expires_at_unix_seconds     INTEGER NOT NULL CHECK (expires_at_unix_seconds > 0),
             state                       TEXT NOT NULL CHECK (state IN ('active', 'reserved', 'consumed', 'withdrawn')),
             revision                    INTEGER NOT NULL CHECK (revision > 0),
             reservation_id              TEXT,
             swap_id                     TEXT,
             updated_request_id          TEXT NOT NULL,
             CHECK (pair != 'monero' OR direction = 'taker_sells_lez'),
             FOREIGN KEY (swap_id) REFERENCES swaps(id) ON DELETE RESTRICT,
             CHECK (
                 (state IN ('active', 'withdrawn') AND reservation_id IS NULL AND swap_id IS NULL)
                 OR (state = 'reserved' AND reservation_id IS NOT NULL AND swap_id IS NULL)
                 OR (state = 'consumed' AND reservation_id IS NOT NULL AND swap_id IS NOT NULL)
             )
         ) STRICT;
CREATE TABLE maker_external_price_heads (
             pair                        TEXT NOT NULL CHECK (pair IN ('bitcoin', 'monero', 'zcash')),
             direction                   TEXT NOT NULL CHECK (direction IN ('taker_sells_foreign', 'taker_sells_lez')),
             source_identity_sha256      BLOB NOT NULL CHECK (length(source_identity_sha256) = 32),
             source_revision             INTEGER NOT NULL CHECK (source_revision > 0),
             observed_at_unix_seconds    INTEGER NOT NULL CHECK (observed_at_unix_seconds > 0),
             lez_units_per_lot           INTEGER NOT NULL CHECK (lez_units_per_lot > 0),
             foreign_units_per_lot       INTEGER NOT NULL CHECK (foreign_units_per_lot > 0),
             PRIMARY KEY (pair, direction, source_identity_sha256),
             CHECK (pair != 'monero' OR direction = 'taker_sells_lez')
         ) STRICT;
CREATE TABLE maker_zec_negotiations (
             offer_id                  TEXT PRIMARY KEY NOT NULL,
             reservation_id            TEXT NOT NULL UNIQUE,
             payload_version           INTEGER NOT NULL CHECK (payload_version = 1),
             offer_commitment           BLOB NOT NULL CHECK (length(offer_commitment) = 32),
             maker_chat_identity        BLOB NOT NULL CHECK (length(maker_chat_identity) = 33),
             taker_chat_identity        BLOB NOT NULL CHECK (length(taker_chat_identity) = 33),
             foreign_units              INTEGER NOT NULL CHECK (foreign_units > 0),
             lez_units                  BLOB NOT NULL CHECK (length(lez_units) = 16),
             reserved_at_unix_seconds   INTEGER NOT NULL CHECK (reserved_at_unix_seconds > 0),
             agreement_commitment       BLOB NOT NULL CHECK (length(agreement_commitment) = 32),
             maker_proposal_wire        BLOB NOT NULL CHECK (
                 length(maker_proposal_wire) BETWEEN 1 AND 16384
             ),
             state                      TEXT NOT NULL CHECK (state IN ('proposed', 'completed')),
             final_agreement_wire       BLOB CHECK (
                 final_agreement_wire IS NULL
                 OR length(final_agreement_wire) BETWEEN 1 AND 16384
             ),
             swap_id                    TEXT,
             updated_request_id         TEXT NOT NULL,
             FOREIGN KEY (offer_id) REFERENCES maker_offers(offer_id) ON DELETE RESTRICT,
             FOREIGN KEY (swap_id) REFERENCES swaps(id) ON DELETE RESTRICT,
             CHECK (maker_chat_identity != taker_chat_identity),
             CHECK (
                 (state = 'proposed' AND final_agreement_wire IS NULL AND swap_id IS NULL)
                 OR (state = 'completed' AND final_agreement_wire IS NOT NULL AND swap_id IS NOT NULL)
             )
         ) STRICT;
CREATE TABLE maker_btc_negotiations (
             offer_id                     TEXT PRIMARY KEY NOT NULL,
             reservation_id               TEXT NOT NULL UNIQUE,
             payload_version              INTEGER NOT NULL CHECK (payload_version = 1),
             offer_commitment              BLOB NOT NULL CHECK (length(offer_commitment) = 32),
             maker_agreement_identity      BLOB NOT NULL CHECK (length(maker_agreement_identity) = 33),
             taker_agreement_identity      BLOB NOT NULL CHECK (length(taker_agreement_identity) = 33),
             foreign_units                 INTEGER NOT NULL CHECK (foreign_units > 0),
             lez_units                     BLOB NOT NULL CHECK (length(lez_units) = 16),
             reserved_at_unix_seconds      INTEGER NOT NULL CHECK (reserved_at_unix_seconds > 0),
             agreement_commitment          BLOB NOT NULL CHECK (length(agreement_commitment) = 32),
             maker_proposal_wire           BLOB NOT NULL CHECK (
                 length(maker_proposal_wire) BETWEEN 1 AND 16384
             ),
             maker_contribution_wire       BLOB CHECK (
                 maker_contribution_wire IS NULL
                 OR length(maker_contribution_wire) BETWEEN 1 AND 2048
             ),
             taker_contribution_wire       BLOB CHECK (
                 taker_contribution_wire IS NULL
                 OR length(taker_contribution_wire) BETWEEN 1 AND 2048
             ),
             state                         TEXT NOT NULL CHECK (state IN ('proposed', 'completed')),
             final_agreement_wire          BLOB CHECK (
                 final_agreement_wire IS NULL
                 OR length(final_agreement_wire) BETWEEN 1 AND 16384
             ),
             swap_id                       TEXT,
             updated_request_id            TEXT NOT NULL,
             FOREIGN KEY (offer_id) REFERENCES maker_offers(offer_id) ON DELETE RESTRICT,
             FOREIGN KEY (swap_id) REFERENCES swaps(id) ON DELETE RESTRICT,
             CHECK (maker_agreement_identity != taker_agreement_identity),
             CHECK ((maker_contribution_wire IS NULL) = (taker_contribution_wire IS NULL)),
             CHECK (
                 (state = 'proposed' AND final_agreement_wire IS NULL AND swap_id IS NULL)
                 OR (state = 'completed' AND final_agreement_wire IS NOT NULL AND swap_id IS NOT NULL)
             )
         ) STRICT;
CREATE TABLE maker_xmr_negotiations (
             offer_id                     TEXT PRIMARY KEY NOT NULL,
             reservation_id               TEXT NOT NULL UNIQUE,
             payload_version              INTEGER NOT NULL CHECK (payload_version = 1),
             offer_commitment              BLOB NOT NULL CHECK (length(offer_commitment) = 32),
             maker_agreement_identity      BLOB NOT NULL CHECK (length(maker_agreement_identity) = 33),
             taker_agreement_identity      BLOB NOT NULL CHECK (length(taker_agreement_identity) = 33),
             foreign_units                 INTEGER NOT NULL CHECK (foreign_units > 0),
             lez_units                     BLOB NOT NULL CHECK (length(lez_units) = 16),
             reserved_at_unix_seconds      INTEGER NOT NULL CHECK (reserved_at_unix_seconds > 0),
             agreement_commitment          BLOB NOT NULL CHECK (length(agreement_commitment) = 32),
             stage_a_wire                  BLOB NOT NULL CHECK (
                 length(stage_a_wire) BETWEEN 1 AND 276480
             ),
             state                         TEXT NOT NULL CHECK (state IN ('stage_a_accepted', 'activated')),
             activation_wire               BLOB CHECK (
                 activation_wire IS NULL OR length(activation_wire) BETWEEN 1 AND 2048
             ),
             activation_commitment         BLOB CHECK (
                 activation_commitment IS NULL OR length(activation_commitment) = 32
             ),
             activated_at_unix_seconds     INTEGER CHECK (
                 activated_at_unix_seconds IS NULL OR activated_at_unix_seconds > 0
             ),
             swap_id                       TEXT,
             updated_request_id            TEXT NOT NULL,
             FOREIGN KEY (offer_id) REFERENCES maker_offers(offer_id) ON DELETE RESTRICT,
             FOREIGN KEY (swap_id) REFERENCES swaps(id) ON DELETE RESTRICT,
             CHECK (maker_agreement_identity != taker_agreement_identity),
             CHECK (
                 (state = 'stage_a_accepted'
                  AND activation_wire IS NULL AND activation_commitment IS NULL
                  AND activated_at_unix_seconds IS NULL AND swap_id IS NULL)
                 OR
                 (state = 'activated'
                  AND activation_wire IS NOT NULL AND activation_commitment IS NOT NULL
                  AND activated_at_unix_seconds IS NOT NULL AND swap_id IS NOT NULL)
             )
         ) STRICT;
CREATE TABLE zec_sdk_agreements (
            local_role          TEXT NOT NULL CHECK (local_role IN ('maker', 'taker')),
            swap_id             TEXT NOT NULL,
            payload_version     INTEGER NOT NULL CHECK (payload_version > 0),
            agreement_wire      BLOB NOT NULL,
            accepted_at         INTEGER NOT NULL CHECK (accepted_at >= 0),
            accepted_revision   INTEGER NOT NULL CHECK (accepted_revision >= 0),
            active_revision     INTEGER NOT NULL DEFAULT 0 CHECK (active_revision >= 0),
            PRIMARY KEY (local_role, swap_id),
            CHECK (active_revision >= accepted_revision)
        ) STRICT;
CREATE TABLE zec_sdk_first_lock_intents (
            local_role          TEXT NOT NULL,
            swap_id             TEXT NOT NULL,
            predecessor_revision INTEGER NOT NULL CHECK (predecessor_revision >= 0),
            payload_version     INTEGER NOT NULL CHECK (payload_version > 0),
            payload_json        TEXT NOT NULL,
            closed_revision     INTEGER CHECK (
                closed_revision IS NULL OR closed_revision = predecessor_revision + 1
            ),
            PRIMARY KEY (local_role, swap_id),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE zec_sdk_claim_supersessions (
            local_role          TEXT NOT NULL,
            swap_id             TEXT NOT NULL,
            replan_index        INTEGER NOT NULL CHECK (replan_index > 0),
            payload_version     INTEGER NOT NULL CHECK (payload_version > 0),
            payload_json        TEXT NOT NULL,
            superseded_payload_version INTEGER NOT NULL CHECK (superseded_payload_version > 0),
            superseded_payload_json    TEXT NOT NULL,
            PRIMARY KEY (local_role, swap_id, replan_index),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE zec_sdk_first_lock_supersessions (
            local_role          TEXT NOT NULL,
            swap_id             TEXT NOT NULL,
            replan_index        INTEGER NOT NULL CHECK (replan_index > 0),
            payload_version     INTEGER NOT NULL CHECK (payload_version > 0),
            payload_json        TEXT NOT NULL,
            superseded_payload_version INTEGER NOT NULL CHECK (superseded_payload_version > 0),
            superseded_payload_json    TEXT NOT NULL,
            PRIMARY KEY (local_role, swap_id, replan_index),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE zec_sdk_first_lock_transitions (
            local_role          TEXT NOT NULL,
            swap_id             TEXT NOT NULL,
            predecessor_revision INTEGER NOT NULL CHECK (predecessor_revision >= 0),
            committed_revision  INTEGER NOT NULL CHECK (
                committed_revision = predecessor_revision + 1
            ),
            payload_version     INTEGER NOT NULL CHECK (payload_version > 0),
            payload_json        TEXT NOT NULL,
            PRIMARY KEY (local_role, swap_id, predecessor_revision),
            UNIQUE (local_role, swap_id, committed_revision),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE zec_sdk_maker_lock_intents (
            local_role          TEXT NOT NULL CHECK (local_role = 'maker'),
            swap_id             TEXT NOT NULL,
            staged_revision     INTEGER NOT NULL CHECK (staged_revision >= 0),
            payload_version     INTEGER NOT NULL CHECK (payload_version > 0),
            payload_json        TEXT NOT NULL,
            closed_revision     INTEGER CHECK (
                closed_revision IS NULL OR closed_revision > staged_revision
            ),
            PRIMARY KEY (local_role, swap_id),
            UNIQUE (local_role, swap_id, staged_revision),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE zec_sdk_maker_lock_transitions (
            local_role          TEXT NOT NULL CHECK (local_role = 'maker'),
            swap_id             TEXT NOT NULL,
            predecessor_revision INTEGER NOT NULL CHECK (predecessor_revision >= 0),
            committed_revision  INTEGER NOT NULL CHECK (
                committed_revision = predecessor_revision + 1
            ),
            intent_staged_revision INTEGER NOT NULL CHECK (
                intent_staged_revision >= 0
                AND intent_staged_revision <= predecessor_revision
            ),
            payload_version     INTEGER NOT NULL CHECK (payload_version > 0),
            payload_json        TEXT NOT NULL,
            PRIMARY KEY (local_role, swap_id, predecessor_revision),
            UNIQUE (local_role, swap_id, intent_staged_revision),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE,
            FOREIGN KEY (local_role, swap_id, intent_staged_revision)
                REFERENCES zec_sdk_maker_lock_intents(
                    local_role, swap_id, staged_revision
                ) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE zec_sdk_observed_maker_lock_transitions (
            local_role          TEXT NOT NULL CHECK (local_role = 'taker'),
            swap_id             TEXT NOT NULL,
            predecessor_revision INTEGER NOT NULL CHECK (predecessor_revision >= 0),
            committed_revision  INTEGER NOT NULL CHECK (
                committed_revision = predecessor_revision + 1
            ),
            payload_version     INTEGER NOT NULL CHECK (payload_version > 0),
            payload_json        TEXT NOT NULL,
            PRIMARY KEY (local_role, swap_id, predecessor_revision),
            UNIQUE (local_role, swap_id, committed_revision),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE zec_sdk_claim_materials (
            local_role          TEXT NOT NULL CHECK (local_role IN ('maker', 'taker')),
            swap_id             TEXT NOT NULL,
            purpose             TEXT NOT NULL CHECK (
                purpose IN ('local_first_claim', 'observed_followup_claim')
            ),
            created_revision    INTEGER NOT NULL CHECK (created_revision >= 0),
            envelope_version    INTEGER NOT NULL CHECK (envelope_version > 0),
            ciphertext          BLOB NOT NULL CHECK (length(ciphertext) = 48),
            nonce               BLOB NOT NULL CHECK (length(nonce) = 24),
            key_id              TEXT NOT NULL CHECK (
                length(CAST(key_id AS BLOB)) BETWEEN 1 AND 128
            ),
            fingerprint         BLOB NOT NULL CHECK (length(fingerprint) = 32),
            PRIMARY KEY (local_role, swap_id),
            UNIQUE (local_role, swap_id, created_revision),
            UNIQUE (key_id, nonce),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE zec_sdk_claim_intents (
            local_role          TEXT NOT NULL CHECK (local_role IN ('maker', 'taker')),
            swap_id             TEXT NOT NULL,
            staged_revision     INTEGER NOT NULL CHECK (staged_revision >= 0),
            material_created_revision INTEGER NOT NULL CHECK (
                material_created_revision >= 0
                AND material_created_revision <= staged_revision
            ),
            payload_version     INTEGER NOT NULL CHECK (payload_version > 0),
            payload_json        TEXT NOT NULL,
            protected_version   INTEGER NOT NULL CHECK (protected_version > 0),
            protected_ciphertext BLOB NOT NULL CHECK (
                length(protected_ciphertext) BETWEEN 17 AND 2000016
            ),
            protected_nonce     BLOB NOT NULL CHECK (length(protected_nonce) = 24),
            protected_key_id    TEXT NOT NULL CHECK (
                length(CAST(protected_key_id AS BLOB)) BETWEEN 1 AND 128
            ),
            protected_fingerprint BLOB NOT NULL CHECK (
                length(protected_fingerprint) = 32
            ),
            closed_revision     INTEGER CHECK (
                closed_revision IS NULL OR closed_revision > staged_revision
            ),
            PRIMARY KEY (local_role, swap_id),
            UNIQUE (local_role, swap_id, staged_revision),
            UNIQUE (protected_key_id, protected_nonce),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE,
            FOREIGN KEY (local_role, swap_id, material_created_revision)
                REFERENCES zec_sdk_claim_materials(
                    local_role, swap_id, created_revision
                ) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE zec_sdk_owned_claim_transitions (
            local_role          TEXT NOT NULL CHECK (local_role IN ('maker', 'taker')),
            swap_id             TEXT NOT NULL,
            transition_kind     TEXT NOT NULL CHECK (
                transition_kind IN ('revealing_lez', 'followup_zcash')
            ),
            predecessor_revision INTEGER NOT NULL CHECK (predecessor_revision >= 0),
            committed_revision  INTEGER NOT NULL CHECK (
                committed_revision = predecessor_revision + 1
            ),
            intent_staged_revision INTEGER NOT NULL CHECK (
                intent_staged_revision >= 0
                AND intent_staged_revision <= predecessor_revision
            ),
            payload_version     INTEGER NOT NULL CHECK (payload_version > 0),
            payload_json        TEXT NOT NULL,
            PRIMARY KEY (local_role, swap_id, predecessor_revision),
            UNIQUE (local_role, swap_id, committed_revision),
            UNIQUE (local_role, swap_id, intent_staged_revision),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE,
            FOREIGN KEY (local_role, swap_id, intent_staged_revision)
                REFERENCES zec_sdk_claim_intents(
                    local_role, swap_id, staged_revision
                ) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE zec_sdk_observed_claim_transitions (
            local_role          TEXT NOT NULL CHECK (local_role IN ('maker', 'taker')),
            swap_id             TEXT NOT NULL,
            transition_kind     TEXT NOT NULL CHECK (
                transition_kind IN ('observed_revealing_lez', 'observed_followup_zcash')
            ),
            predecessor_revision INTEGER NOT NULL CHECK (predecessor_revision >= 0),
            committed_revision  INTEGER NOT NULL CHECK (
                committed_revision = predecessor_revision + 1
            ),
            material_created_revision INTEGER,
            payload_version     INTEGER NOT NULL CHECK (payload_version > 0),
            payload_json        TEXT NOT NULL,
            PRIMARY KEY (local_role, swap_id, predecessor_revision),
            UNIQUE (local_role, swap_id, committed_revision),
            CHECK (
                (transition_kind = 'observed_revealing_lez'
                    AND material_created_revision = committed_revision)
                OR
                (transition_kind = 'observed_followup_zcash'
                    AND material_created_revision IS NULL)
            ),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE,
            FOREIGN KEY (local_role, swap_id, material_created_revision)
                REFERENCES zec_sdk_claim_materials(
                    local_role, swap_id, created_revision
                ) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE zec_sdk_refund_intents (
            local_role TEXT NOT NULL CHECK (local_role IN ('maker', 'taker')),
            swap_id TEXT NOT NULL,
            staged_revision INTEGER NOT NULL CHECK (staged_revision >= 0),
            payload_version INTEGER NOT NULL CHECK (payload_version > 0),
            payload_json TEXT NOT NULL,
            PRIMARY KEY (local_role, swap_id),
            UNIQUE (local_role, swap_id, staged_revision),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE zec_sdk_refund_transitions (
            local_role TEXT NOT NULL CHECK (local_role IN ('maker', 'taker')),
            swap_id TEXT NOT NULL,
            predecessor_revision INTEGER NOT NULL CHECK (predecessor_revision >= 0),
            committed_revision INTEGER NOT NULL CHECK (
                committed_revision = predecessor_revision + 1
            ),
            transition_kind TEXT NOT NULL CHECK (
                transition_kind IN ('owned', 'observed')
            ),
            payload_version INTEGER NOT NULL CHECK (payload_version > 0),
            payload_json TEXT NOT NULL,
            retained_intent_version INTEGER,
            retained_intent_json TEXT,
            intent_staged_revision INTEGER,
            PRIMARY KEY (local_role, swap_id, predecessor_revision),
            UNIQUE (local_role, swap_id, committed_revision),
            CHECK (
                (transition_kind = 'owned'
                    AND retained_intent_version IS NOT NULL
                    AND retained_intent_json IS NOT NULL
                    AND intent_staged_revision IS NOT NULL
                    AND intent_staged_revision >= 0
                    AND intent_staged_revision <= predecessor_revision)
                OR
                (transition_kind = 'observed'
                    AND retained_intent_version IS NULL
                    AND retained_intent_json IS NULL
                    AND intent_staged_revision IS NULL)
            ),
            FOREIGN KEY (local_role, swap_id)
                REFERENCES zec_sdk_agreements(local_role, swap_id) ON DELETE CASCADE
        ) STRICT;
CREATE TABLE public_effect_journal (
             swap_id               TEXT NOT NULL,
             local_role            TEXT NOT NULL CHECK (local_role IN ('maker', 'taker')),
             chain                 TEXT NOT NULL CHECK (chain IN ('bitcoin', 'lez')),
             operation             TEXT NOT NULL CHECK (operation IN ('funding', 'claim', 'refund')),
             predecessor_revision  INTEGER NOT NULL CHECK (predecessor_revision >= 0),
             agreement_commitment  BLOB NOT NULL CHECK (length(agreement_commitment) = 32),
             expected_effect_id    TEXT NOT NULL CHECK (
                 length(expected_effect_id) BETWEEN 1 AND 512
             ),
             exact_public_bytes    BLOB NOT NULL CHECK (
                 length(exact_public_bytes) BETWEEN 1 AND 4194304
             ),
             public_bytes_sha256   BLOB NOT NULL CHECK (length(public_bytes_sha256) = 32),
             state                 TEXT NOT NULL CHECK (
                 state IN ('prepared', 'started', 'accepted', 'rejected', 'unknown')
             ),
             attempt_count         INTEGER NOT NULL CHECK (attempt_count IN (0, 1)),
             revision              INTEGER NOT NULL CHECK (revision BETWEEN 0 AND 3),
             PRIMARY KEY (
                 swap_id, local_role, chain, operation, predecessor_revision
             ),
             UNIQUE (chain, expected_effect_id),
             CHECK (
                 (state = 'prepared' AND attempt_count = 0 AND revision = 0)
                 OR (state = 'started' AND attempt_count = 1 AND revision = 1)
                 OR (state IN ('rejected', 'unknown') AND attempt_count = 1 AND revision = 2)
                 OR (state = 'accepted' AND (
                     (attempt_count = 0 AND revision = 1)
                     OR (attempt_count = 1 AND revision IN (2, 3))
                 ))
             )
         ) STRICT;
INSERT INTO public_effect_journal VALUES('v041-btc-swap','maker','lez','claim',2,X'c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1','lez-claim-transaction-0001',X'21222324',X'23b867a8fe4936acd31822ee90f091e4aa0c6dd2395ad577786cd294f84c4e01','prepared',0,0);
CREATE INDEX chain_events_swap_role_sequence
            ON chain_events (swap_id, funded_by, sequence);
CREATE INDEX operator_alert_swap_pending_sequence
            ON operator_alert_outbox (swap_id, acknowledged, alert_sequence);
CREATE INDEX operator_alert_pending_severity_sequence
            ON operator_alert_outbox (acknowledged, severity, alert_sequence);
CREATE INDEX maker_actor_processes_due
            ON maker_actor_processes (desired_state, schedule_state, next_attempt_at, swap_id);
CREATE UNIQUE INDEX maker_actor_manual_actions_one_open
            ON maker_actor_manual_actions (swap_id)
            WHERE state IN ('queued', 'leased');
CREATE INDEX maker_offers_discovery
             ON maker_offers (state, expires_at_unix_seconds, pair, direction, offer_id);
CREATE INDEX maker_zec_negotiations_state_reservation
             ON maker_zec_negotiations (state, reservation_id);
CREATE INDEX maker_btc_negotiations_state_reservation
             ON maker_btc_negotiations (state, reservation_id);
CREATE INDEX maker_xmr_negotiations_state_reservation
             ON maker_xmr_negotiations (state, reservation_id);
CREATE INDEX zec_sdk_open_first_lock_intents
            ON zec_sdk_first_lock_intents (local_role, swap_id)
            WHERE closed_revision IS NULL;
CREATE INDEX zec_sdk_open_maker_lock_intents
            ON zec_sdk_maker_lock_intents (local_role, swap_id)
            WHERE closed_revision IS NULL;
CREATE INDEX zec_sdk_open_claim_intents
            ON zec_sdk_claim_intents (local_role, swap_id)
            WHERE closed_revision IS NULL;
COMMIT;
PRAGMA user_version = 22;
