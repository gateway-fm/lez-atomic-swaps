#!/usr/bin/env python3
"""daemon-fault-proxy.py: a test tool that loses monerod's answer to a submitted transaction.

    daemon-fault-proxy.py --listen 127.0.0.1:PORT --upstream 127.0.0.1:PORT \\
        --daemon-login FILE --fault close|http500|none --log FILE

Sits between a wallet-rpc (its --daemon-address points here) and monerod and
forwards every HTTP request unchanged, one upstream connection per wallet
connection, so monerod's per-connection Digest login passes through. The
first `/sendrawtransaction` is forwarded too; once monerod has answered it,
the proxy asks monerod (with the login in FILE, `user:password`) for its pool
and logs it, then, by --fault, closes the wallet's connection without the
answer (`close`) or answers HTTP 500 in its place (`http500`). Every later
request passes. Each request is logged as one JSON line: path, upstream
status, and for `/sendrawtransaction` monerod's answer, the pool after it and
what the wallet got. `scripts/run-monero-funding-fault-e2e.sh` runs it on the
host, for one wallet-rpc in host network mode; nothing in a swap needs it.
"""
import argparse
import asyncio
import json
import sys
import subprocess
import time


async def read_message(reader):
    """One HTTP/1.1 message head and its Content-Length body; None at EOF."""
    head = await reader.readuntil(b'\r\n\r\n')
    length = 0
    for line in head.split(b'\r\n')[1:]:
        name, _, value = line.partition(b':')
        if name.strip().lower() == b'content-length':
            length = int(value.strip())
    body = await reader.readexactly(length) if length else b''
    return head, body


def pool_hashes(upstream, login_file):
    """monerod's pool, read with its Digest login (a call of its own)."""
    try:
        answer = subprocess.run(
            ['curl', '--silent', '--show-error', '--fail', '--max-time', '10', '--digest',
             '--config', '-', '--header', 'content-type: application/json',
             '--data-binary', '{}', f'http://{upstream}/get_transaction_pool_hashes'],
            input=f'user = "{open(login_file, encoding="utf-8").read().strip()}"\n',
            capture_output=True, text=True, check=True)
        return json.loads(answer.stdout).get('tx_hashes', [])
    except (OSError, subprocess.CalledProcessError, ValueError) as error:
        return {'error': str(error)}


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--listen', required=True)
    parser.add_argument('--upstream', required=True)
    parser.add_argument('--daemon-login', required=True)
    parser.add_argument('--fault', choices=['close', 'http500', 'none'], required=True)
    parser.add_argument('--log', required=True)
    args = parser.parse_args()
    log = open(args.log, 'a', buffering=1, encoding='utf-8')
    state = {'faulted': False}

    def record(entry):
        entry['time'] = round(time.time(), 3)
        log.write(json.dumps(entry, sort_keys=True) + '\n')

    async def handle(client_reader, client_writer):
        up_host, _, up_port = args.upstream.rpartition(':')
        upstream_reader, upstream_writer = await asyncio.open_connection(up_host, int(up_port))
        try:
            while True:
                try:
                    head, body = await read_message(client_reader)
                except (asyncio.IncompleteReadError, ConnectionError):
                    return
                path = head.split(b' ', 2)[1].decode()
                upstream_writer.write(head + body)
                await upstream_writer.drain()
                answer_head, answer_body = await read_message(upstream_reader)
                status = int(answer_head.split(b' ', 2)[1])
                entry = {'path': path, 'upstream_status': status}
                if path == '/sendrawtransaction' and status == 200:
                    entry['daemon_answer'] = json.loads(answer_body)
                    entry['request_tx_hex_bytes'] = len(json.loads(body).get('tx_as_hex', '')) // 2
                    if not state['faulted'] and args.fault != 'none':
                        state['faulted'] = True
                        entry['pool_after_daemon_answer'] = await asyncio.to_thread(
                            pool_hashes, args.upstream, args.daemon_login)
                        entry['wallet_got'] = args.fault
                        record(entry)
                        if args.fault == 'http500':
                            client_writer.write(
                                b'HTTP/1.1 500 Internal Server Error\r\n'
                                b'Content-Length: 0\r\nConnection: close\r\n\r\n')
                            await client_writer.drain()
                        return
                    entry['wallet_got'] = 'answer'
                record(entry)
                client_writer.write(answer_head + answer_body)
                await client_writer.drain()
        except Exception as error:  # logged: a proxy failure is not a fault injected
            record({'proxy_error': repr(error)})
            raise
        finally:
            for writer in (upstream_writer, client_writer):
                writer.close()

    async def serve():
        host, _, port = args.listen.rpartition(':')
        server = await asyncio.start_server(handle, host, int(port))
        record({'event': 'listening', 'listen': args.listen, 'upstream': args.upstream,
                'fault': args.fault})
        async with server:
            await server.serve_forever()

    try:
        asyncio.run(serve())
    except KeyboardInterrupt:
        sys.exit(0)


if __name__ == '__main__':
    main()
