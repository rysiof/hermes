"""asyncua's client against kcore's OPC UA server and the sample's plant, both on the host: what
samples/opcua_server does on QEMU, without QEMU, so that it's quick to see when the server's at fault."""

import asyncio
import subprocess
import unittest

import opcua_peer

SERVER = "tools/opcua_host/opcua_host"


class AsyncuaAgainstTheHostServer(unittest.TestCase):
    def test_a_whole_session(self):
        server = subprocess.Popen([SERVER, "0"], stdout=subprocess.PIPE, text=True)
        try:
            port = int(server.stdout.readline().split()[-1])
            asyncio.run(opcua_peer.run(f"opc.tcp://127.0.0.1:{port}", stop=True))
            # Writing "stop" to the mode ends it once the client's gone.
            self.assertEqual(server.wait(timeout=30), 0)
        finally:
            server.kill()


if __name__ == "__main__":
    unittest.main()
