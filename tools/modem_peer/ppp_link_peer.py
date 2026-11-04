"""The far end of `tests/cellular:ppp`: PPP straight on the line, asking for CHAP, then judged on what came."""

import line
import ppp


def main():
    args = line.arguments(lambda p: p.add_argument("--auth", default="chap"))
    wire = line.Line(args.socket)
    peer = ppp.PppPeer(wire.write, auth=args.auth, log=line.say)
    wire.feed = peer.feed
    wire.serve(on_connect=peer.start)
    line.ready()

    def judge():
        problems = []
        for wanted in ("lcp open", "authenticated", "ipcp open", "terminated by the client", "restarted by the client"):
            if wanted not in peer.events:
                problems.append(f"never {wanted}: {peer.events}")
        if "answered the corrupted frame" in peer.events:
            problems.append("an Echo-Request with a bad FCS was answered")
        for name, least in (("icmp-echo", 1), ("udp-7", 3), ("echo-reply", 1), ("echo-request", 1)):
            if peer.counts.get(name, 0) < least:
                problems.append(f"{name}: {peer.counts.get(name, 0)}, wanted {least} at least")
        for name in ("bad-ip", "ip-from-elsewhere", "malformed", "ip-before-ipcp", "ipcp-before-auth"):
            if name in peer.counts:
                problems.append(f"{name}: {peer.counts[name]}")
        if peer.decoder.bad_fcs:
            problems.append(f"{peer.decoder.bad_fcs} frames from the client failed their FCS")
        line.say(f"counts {peer.counts}")
        return problems

    line.run_until_told(judge)


if __name__ == "__main__":
    main()
