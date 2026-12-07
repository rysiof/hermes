"""The far end of the LwM2M tests over QEMU's slirp: Eclipse Leshan on the host, with its CoAP port told to
the guest in the low two bytes of its MAC address, `{peer:mac}`, and driven by `lwm2m_checks`. With `--psk`,
identity:hexkey, the endpoint's PSK is given to Leshan first, and the port told is CoAP over DTLS's."""

import leshan
import line
import lwm2m_checks


def main():
    def extra(parser):
        parser.add_argument("--endpoint", required=True)
        parser.add_argument("--lifetime", type=int, default=30)
        parser.add_argument("--no-temperature", action="store_true")
        parser.add_argument("--psk", help="identity:hexkey, for DTLS")

    args = line.arguments(extra)
    jar = next(path for path in args.data if path.endswith(".jar"))
    server = leshan.Leshan(jar, log=line.say)
    port = server.coap_port
    if args.psk:
        identity, key = args.psk.split(":")
        server.add_psk(args.endpoint, identity, key)
        port = server.coaps_port
    checks = lwm2m_checks.Checks(
        server,
        args.endpoint,
        log=line.say,
        lifetime=args.lifetime,
        temperature=not args.no_temperature,
        secure=bool(args.psk),
    )
    checks.start()
    line.ready(mac=f"52:54:00:43:{port >> 8:02x}:{port & 0xff:02x}", port=port)

    def judge():
        problems = checks.finish()
        server.stop()
        if problems:
            line.say(server.log_tail()[-800:])
        return problems

    line.run_until_told(judge)


if __name__ == "__main__":
    main()
