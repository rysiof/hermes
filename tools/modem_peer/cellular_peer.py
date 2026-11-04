"""The far end of `tests/cellular:modem` and of the `cellular` sample: our own modem simulator on the line, with
our own PPP peer behind its data call, asking for PAP. Its UDP port 5683 is a CoAP server of /hello, or with
`--leshan` a relay to Eclipse Leshan on the host, which then drives the LwM2M client by `lwm2m_checks`."""

import line
import modem
import ppp


def main():
    def extra(parser):
        parser.add_argument("--auth", default="pap")
        parser.add_argument("--leshan", action="store_true")
        parser.add_argument("--endpoint", default="hermes-cellular")
        parser.add_argument("--lifetime", type=int, default=30)

    args = line.arguments(extra)
    wire = line.Line(args.socket)
    peers = []
    server = checks = None
    if args.leshan:
        import leshan
        import lwm2m_checks

        jar = next(path for path in args.data if path.endswith(".jar"))
        server = leshan.Leshan(jar, log=line.say)
        checks = lwm2m_checks.Checks(server, args.endpoint, log=line.say, lifetime=args.lifetime)
        checks.start()

    def data_call(write):
        peer = ppp.PppPeer(write, auth=args.auth, log=line.say, corrupt_once=False)
        if server:
            ppp.UdpRelay(peer, 5683, ("127.0.0.1", server.coap_port))
        else:
            peer.services[5683] = ppp.coap_hello
        peers.append(peer)
        peer.start()
        return peer.feed

    sim = modem.ModemSim(wire.write, data_call, log=line.say)
    wire.feed = sim.feed
    wire.serve()
    line.ready()

    def judge():
        problems = []
        for wanted in (
            "radio on",
            "PDP context 1, APN hermes.test",
            "into CMUX",
            "multiplexer open",
            "channel 1 open",
            "channel 2 open",
            "modem status answered",
            "modem status from the TE for channel 1",
            "dialled on channel 2",
            "close down",
        ):
            if wanted not in sim.events:
                problems.append(f"the modem never saw: {wanted}")
        wanted_first = ["AT", "ATE0", "AT+CMEE=1", "AT+CGMI", "AT+CGMM", "AT+CGSN", "AT+CFUN=1", "AT+CIMI", "AT+CMUX=0"]
        remaining = iter(sim.commands)
        if not all(any(c == w for c in remaining) for w in wanted_first):
            problems.append(f"the commands before CMUX weren't all there in order: {sim.commands[:14]}")
        if sim.decoder.bad_fcs:
            problems.append(f"{sim.decoder.bad_fcs} CMUX frames from the TE failed their FCS")
        if not peers:
            problems.append("no data call")
        for index, peer in enumerate(peers):
            # Every call but the last of a test is hung up before the run ends; the sample's is too.
            ending = ("terminated by the client",) if index + 1 < len(peers) or server else ()
            for wanted in ("lcp open", "authenticated", "ipcp open", *ending):
                if wanted not in peer.events:
                    problems.append(f"PPP never {wanted}: {peer.events}")
            if peer.decoder.bad_fcs:
                problems.append(f"{peer.decoder.bad_fcs} PPP frames from the TE failed their FCS")
            line.say(f"ppp counts {peer.counts}")
        if server:
            problems += checks.finish()
            server.stop()
        else:
            if sum(p.counts.get("udp-7", 0) for p in peers) < 1:
                problems.append("no UDP echoed through the modem")
            if sum(p.counts.get("coap-request", 0) for p in peers) < 1:
                problems.append("no CoAP through the modem")
        return problems

    line.run_until_told(judge)


if __name__ == "__main__":
    main()
