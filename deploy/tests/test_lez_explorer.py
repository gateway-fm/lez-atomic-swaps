"""The LEZ explorer reads LEZ v0.4.1 transactions and receipts in the shape
the indexer's JSON-RPC returns them (lez/indexer/service/protocol in LEZ
v0.4.1): {"Public": {hash, message: {public_context: {actors}, root, fee,
nonces}, witness_set}}, a receipt {success, fee}, a block body's receipts
parallel to its transactions. The v0.2 shape (message.program_id,
account_ids, "Private") no longer exists. Needs Node."""

import json
import pathlib
import shutil
import subprocess
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
EXPLORER = ROOT / 'deploy/images/lez-explorer'
NATIVE = '1' * 32
ESCROW = '7NETSts1DqojGHKFPcz76LkiBexzy4hJ2TQVAa2c9BvE'
PAYER = 'Gn4bxZ8m3mLz9ykQ6c9rGzV2uHq4Hjc8KXKpJ6Q9pSi1'
TX = {'Public': {
    'hash': 'ab' * 32,
    'message': {
        'public_context': {'actors': [
            {'actor': {'account_id': ESCROW, 'program_account_id': ESCROW}, 'authority': 'None'},
            {'actor': {'account_id': PAYER, 'program_account_id': NATIVE}, 'authority': 'Signer'}],
            'authorized_accounts': [], 'promotions': [], 'private_signers': []},
        'root': {'to': {'account_id': ESCROW, 'program_account_id': ESCROW}, 'message': [1, 2, 3]},
        'fee': {'payer': PAYER, 'gas_limit': 100000, 'tip': 0, 'max_fee': 7000000},
        'nonces': [[PAYER, 3]],
        'admission_evidence': []},
    'witness_set': {'entries': [{'auth_data': 'AA==', 'next': {'key_type': 'Schnorr', 'key_commitment': 'AA=='}}],
                    'proof': None}}}
RECEIPT = {'success': False, 'fee': {'gas_exec': 100000, 'gas_stor': 812, 'fee_base': 801624, 'tip': 0, 'refund': 0}}


def run(script):
    return json.loads(subprocess.run(
        [shutil.which('node'), '-e', f'const t = require({json.dumps(str(EXPLORER / "public/lez-tx.js"))}); '
         f'const tx = {json.dumps(TX)}; const receipt = {json.dumps(RECEIPT)}; '
         f'process.stdout.write(JSON.stringify({script}));'],
        check=True, capture_output=True, text=True).stdout)


@unittest.skipUnless(shutil.which('node'), 'needs Node')
class Explorer(unittest.TestCase):
    def test_a_transaction_view_shows_the_v041_message_and_its_receipt(self):
        rows = dict(run('t.summary(tx, receipt)'))
        self.assertEqual(rows['Transaction'], 'ab' * 32)
        self.assertEqual(rows['Kind'], 'public')
        self.assertEqual(rows['Result'], 'reverted (fee charged)')
        self.assertEqual(rows['Called'], f'{ESCROW} · program {ESCROW}')
        self.assertEqual(rows['Message'], '3 bytes')
        self.assertEqual(rows['Actors declared'], 2)
        self.assertEqual(rows['Signers'], 1)
        self.assertEqual(rows['Nonces'], f'{PAYER}: 3')
        self.assertEqual(rows['Fee payer'], PAYER)
        self.assertEqual(rows['Fee paid'], '801624')
        self.assertEqual(rows['Witness entries'], 1)

    def test_a_block_row_takes_the_receipt_beside_the_transaction(self):
        self.assertEqual(run('t.blockRow(tx, {success: true, fee: receipt.fee})'),
                         {'hash': 'ab' * 32, 'kind': 'Public', 'called': ESCROW, 'actors': 2, 'result': 'succeeded'})
        self.assertEqual(run('t.blockRow(tx, undefined).result'), '—')

    def test_the_v02_shape_is_not_a_transaction(self):
        self.assertIsNone(run('t.kind({Public: undefined, message: {program_id: "x"}})'))
        self.assertIsNone(run('t.summary({Private: {hash: "x"}}, null)'))

    def test_the_page_and_the_proxy_use_it(self):
        self.assertIn('<script src="/lez-tx.js"></script>', (EXPLORER / 'public/index.html').read_text())
        app = (EXPLORER / 'public/app.js').read_text()
        self.assertNotIn('program_id', app)
        self.assertNotIn('account_ids', app)
        self.assertIn('LezTx.summary(tx, receipt)', app)
        self.assertIn('"getTransactionReceipt"', (EXPLORER / 'server.js').read_text())


if __name__ == '__main__':
    unittest.main()
