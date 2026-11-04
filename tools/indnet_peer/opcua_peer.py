"""asyncua's client, from the FreeOpcUa project, against the image's OPC UA server.

    opcua_peer.py [opc.tcp://host:port] [--stop]

The URL defaults to the image on the run's tap device, 192.0.2.2:4840, which is tried until it answers. It
goes through what samples/opcua_server has: endpoints, the namespace array, browsing, a browse path, reads
of values and attributes, writes that are taken and three that are refused, and a subscription to the plant's
temperature and heater, through which it watches the tank warm to a new setpoint and then cool when the mode's
changed. Then it closes its session, and writes "stop" to Plant.Mode first if it's to end the host's server.
Exits non-zero, saying why, if anything isn't as it should be.
"""

import asyncio
import os
import sys
import time

from asyncua import Client, ua

NAMESPACE = "urn:hermes:samples:opcua_server"
DEFAULT_URL = f"opc.tcp://{os.environ.get('HERMES_TAP_GUEST', '192.0.2.2')}:4840"


class Changes:
    """What the subscription delivers: each node's values, in order."""

    def __init__(self):
        self.values = {}

    def datachange_notification(self, node, value, data):  # asyncua's handler interface
        del data
        self.values.setdefault(node.nodeid.Identifier, []).append(value)

    def count(self, name):
        return len(self.values.get(name, []))


def check(condition, what):
    if not condition:
        raise AssertionError(what)
    print(f"ok: {what}")


async def refused(coroutine, code_name):
    """Runs a call that should fail with this status code, and says what it got."""
    try:
        await coroutine
    except ua.UaStatusCodeError as error:
        got = type(error).__name__
        return got == code_name, got
    return False, "accepted"


async def connect(url, patience):
    deadline = time.monotonic() + patience
    while True:
        client = Client(url, timeout=10)
        try:
            await client.connect()
            return client
        except (OSError, asyncio.TimeoutError):
            if time.monotonic() > deadline:
                raise
            await asyncio.sleep(1)


async def run(url, stop):
    client = await connect(url, 120)
    print(f"connected to {url}")
    try:
        endpoints = await client.get_endpoints()
        check(len(endpoints) == 1, "one endpoint")
        endpoint = endpoints[0]
        check(endpoint.SecurityPolicyUri == "http://opcfoundation.org/UA/SecurityPolicy#None", "SecurityPolicy None")
        check(endpoint.SecurityMode == ua.MessageSecurityMode.None_, "security mode None")
        tokens = [t.TokenType for t in endpoint.UserIdentityTokens]
        check(tokens == [ua.UserTokenType.Anonymous], "anonymous only")

        namespaces = await client.get_namespace_array()
        check(namespaces == ["http://opcfoundation.org/UA/", NAMESPACE], f"namespaces {namespaces}")
        index = await client.get_namespace_index(NAMESPACE)
        check(index == 1, "the plant's namespace is 1")

        state = await client.nodes.server_state.read_value()
        check(state == ua.ServerState.Running, f"server state {state!r}")
        current = await client.nodes.server.get_child(["0:ServerStatus", "0:CurrentTime"])
        print(f"server time {await current.read_value()}")

        objects = client.nodes.objects
        names = sorted([(await child.read_browse_name()).Name for child in await objects.get_children()])
        check(names == ["Plant", "Server"], f"Objects has {names}")
        plant = await objects.get_child([f"{index}:Plant"])
        children = {(await c.read_browse_name()).Name: c for c in await plant.get_children()}
        check(sorted(children) == ["HeaterOn", "Mode", "Setpoint", "Temperature", "Writes"], f"Plant has {sorted(children)}")
        setpoint = await objects.get_child([f"{index}:Plant", f"{index}:Setpoint"])
        check(setpoint.nodeid == ua.NodeId("Plant.Setpoint", index), f"a browse path to {setpoint.nodeid}")
        parents = await setpoint.get_references(refs=ua.ObjectIds.HierarchicalReferences, direction=ua.BrowseDirection.Inverse)
        check([r.NodeId for r in parents] == [plant.nodeid], "the setpoint's parent is the plant")
        definition = await setpoint.read_type_definition()
        check(definition == ua.NodeId(ua.ObjectIds.BaseDataVariableType), "a BaseDataVariableType")

        temperature, heater, mode, writes = (children[n] for n in ("Temperature", "HeaterOn", "Mode", "Writes"))
        check(await setpoint.read_value() == 20.0, "the setpoint reads 20.0")
        check(await mode.read_value() == "auto", "the mode reads auto")
        check(await setpoint.read_data_type() == ua.NodeId(ua.ObjectIds.Double), "the setpoint is a Double")
        check((await setpoint.read_display_name()).Text == "Setpoint", "its display name")
        check(await setpoint.read_node_class() == ua.NodeClass.Variable, "it's a variable")
        access = await setpoint.read_attribute(ua.AttributeIds.AccessLevel)
        check(access.Value.Value == 3, "it can be read and written")
        access = await temperature.read_attribute(ua.AttributeIds.AccessLevel)
        check(access.Value.Value == 1, "the temperature can only be read")
        start = await temperature.read_value()
        print(f"temperature {start}")

        changes = Changes()
        subscription = await client.create_subscription(100, changes)
        await subscription.subscribe_data_change([temperature, heater])
        await setpoint.write_value(ua.Variant(25.0, ua.VariantType.Double))
        check(await setpoint.read_value() == 25.0, "the setpoint takes 25.0")

        ok, got = await refused(setpoint.write_value(ua.Variant(30, ua.VariantType.Int64)), "BadTypeMismatch")
        check(ok, f"an Int64 for the Double is refused: {got}")
        ok, got = await refused(temperature.write_value(ua.Variant(99.0, ua.VariantType.Double)), "BadNotWritable")
        check(ok, f"the temperature can't be written: {got}")
        ok, got = await refused(client.get_node(ua.NodeId("Plant.Pressure", index)).read_value(), "BadNodeIdUnknown")
        check(ok, f"a node that isn't there: {got}")

        await asyncio.sleep(3)
        rising = changes.values.get("Plant.Temperature", [])
        check(len(rising) >= 10, f"{len(rising)} temperatures in 3 s, at 100 ms")
        check(all(b > a for a, b in zip(rising[1:], rising[2:])), f"rising: {rising[1]} to {rising[-1]}")
        check(True in changes.values.get("Plant.HeaterOn", []), "the heater went on")

        await mode.write_value(ua.Variant("manual", ua.VariantType.String))
        await asyncio.sleep(2)
        after = changes.values["Plant.Temperature"]
        check(after[-1] < max(after), f"cooling in manual: {max(after)} to {after[-1]}")
        check(changes.values["Plant.HeaterOn"][-1] is False, "the heater went off")
        check(await writes.read_value() == 2, "two writes taken")

        await subscription.delete()
        await setpoint.write_value(ua.Variant(20.0, ua.VariantType.Double))
        if stop:
            await mode.write_value(ua.Variant("stop", ua.VariantType.String))
        else:
            await mode.write_value(ua.Variant("auto", ua.VariantType.String))
        print(f"notifications: {changes.count('Plant.Temperature')} temperatures, {changes.count('Plant.HeaterOn')} heater states")
    finally:
        await client.disconnect()
    print("disconnected")


def main():
    urls = [a for a in sys.argv[1:] if not a.startswith("--")]
    url = urls[0] if urls else DEFAULT_URL
    stop = "--stop" in sys.argv
    try:
        asyncio.run(run(url, stop))
    except Exception as error:  # pylint: disable=broad-except
        print(f"FAIL: {type(error).__name__}: {error}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
