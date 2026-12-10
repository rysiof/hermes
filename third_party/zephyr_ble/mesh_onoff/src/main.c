/*
 * A mesh node on Zephyr's own mesh stack, host and controller: the Configuration and Health Servers and the Generic
 * OnOff Server and Client, provisioned over PB-ADV by whichever provisioner hears its beacon. Once its client is
 * bound to a key, it switches every node on and off, acknowledged, every two seconds, and prints each status that
 * comes back; its server prints each set. It's the other end of Hermes's tests/mesh, docs/DESIGN.md §7.74: the
 * mesh in it, network to access layer, is Zephyr's; the models' handlers are this app's, as in Zephyr's own
 * samples/bluetooth/mesh.
 *
 * SPDX-License-Identifier: Apache-2.0
 */

#include <zephyr/kernel.h>
#include <zephyr/sys/printk.h>
#include <zephyr/bluetooth/bluetooth.h>
#include <zephyr/bluetooth/mesh.h>

#define OP_ONOFF_GET       BT_MESH_MODEL_OP_2(0x82, 0x01)
#define OP_ONOFF_SET       BT_MESH_MODEL_OP_2(0x82, 0x02)
#define OP_ONOFF_SET_UNACK BT_MESH_MODEL_OP_2(0x82, 0x03)
#define OP_ONOFF_STATUS    BT_MESH_MODEL_OP_2(0x82, 0x04)

static const char *const onoff_str[] = {"off", "on"};
static uint8_t onoff;
static uint16_t own_addr;

static struct bt_mesh_health_srv health_srv;
BT_MESH_HEALTH_PUB_DEFINE(health_pub, 0);

static int onoff_status_send(const struct bt_mesh_model *model, struct bt_mesh_msg_ctx *ctx)
{
	BT_MESH_MODEL_BUF_DEFINE(buf, OP_ONOFF_STATUS, 1);

	bt_mesh_model_msg_init(&buf, OP_ONOFF_STATUS);
	net_buf_simple_add_u8(&buf, onoff);
	return bt_mesh_model_send(model, ctx, &buf, NULL, NULL);
}

static int gen_onoff_get(const struct bt_mesh_model *model, struct bt_mesh_msg_ctx *ctx,
			 struct net_buf_simple *buf)
{
	return onoff_status_send(model, ctx);
}

static int gen_onoff_set_unack(const struct bt_mesh_model *model, struct bt_mesh_msg_ctx *ctx,
			       struct net_buf_simple *buf)
{
	uint8_t val = net_buf_simple_pull_u8(buf);

	if (val > 1) {
		return -EINVAL;
	}
	onoff = val;
	printk("set: %s from 0x%04x%s\n", onoff_str[val], ctx->addr,
	       ctx->addr == own_addr ? " (own)" : "");
	return 0;
}

static int gen_onoff_set(const struct bt_mesh_model *model, struct bt_mesh_msg_ctx *ctx,
			 struct net_buf_simple *buf)
{
	int err = gen_onoff_set_unack(model, ctx, buf);

	if (err) {
		return err;
	}
	return onoff_status_send(model, ctx);
}

static const struct bt_mesh_model_op gen_onoff_srv_op[] = {
	{OP_ONOFF_GET, BT_MESH_LEN_EXACT(0), gen_onoff_get},
	{OP_ONOFF_SET, BT_MESH_LEN_MIN(2), gen_onoff_set},
	{OP_ONOFF_SET_UNACK, BT_MESH_LEN_MIN(2), gen_onoff_set_unack},
	BT_MESH_MODEL_OP_END,
};

static int gen_onoff_status(const struct bt_mesh_model *model, struct bt_mesh_msg_ctx *ctx,
			    struct net_buf_simple *buf)
{
	uint8_t present = net_buf_simple_pull_u8(buf);

	printk("OnOff status from 0x%04x: %s%s\n", ctx->addr, onoff_str[present & 1],
	       ctx->addr == own_addr ? " (own)" : "");
	return 0;
}

static const struct bt_mesh_model_op gen_onoff_cli_op[] = {
	{OP_ONOFF_STATUS, BT_MESH_LEN_MIN(1), gen_onoff_status},
	BT_MESH_MODEL_OP_END,
};

static const struct bt_mesh_model models[] = {
	BT_MESH_MODEL_CFG_SRV,
	BT_MESH_MODEL_HEALTH_SRV(&health_srv, &health_pub),
	BT_MESH_MODEL(BT_MESH_MODEL_ID_GEN_ONOFF_SRV, gen_onoff_srv_op, NULL, NULL),
	BT_MESH_MODEL(BT_MESH_MODEL_ID_GEN_ONOFF_CLI, gen_onoff_cli_op, NULL, NULL),
};

static const struct bt_mesh_elem elements[] = {
	BT_MESH_ELEM(0, models, BT_MESH_MODEL_NONE),
};

static const struct bt_mesh_comp comp = {
	.cid = BT_COMP_ID_LF,
	.elem = elements,
	.elem_count = ARRAY_SIZE(elements),
};

static const uint8_t dev_uuid[16] = {'Z', 'E', 'P', 'H', 'Y', 'R'};

static void prov_complete(uint16_t net_idx, uint16_t addr)
{
	own_addr = addr;
	printk("Provisioned as 0x%04x\n", addr);
}

static const struct bt_mesh_prov prov = {
	.uuid = dev_uuid,
	.complete = prov_complete,
};

int main(void)
{
	static uint8_t tid;
	int err;

	err = bt_enable(NULL);
	if (err) {
		printk("Bluetooth init failed (err %d)\n", err);
		return 0;
	}
	err = bt_mesh_init(&prov, &comp);
	if (err) {
		printk("Initializing mesh failed (err %d)\n", err);
		return 0;
	}
	bt_mesh_prov_enable(BT_MESH_PROV_ADV);
	printk("Mesh initialized\n");

	for (;;) {
		k_sleep(K_SECONDS(2));
		if (!bt_mesh_is_provisioned() || models[3].keys[0] == BT_MESH_KEY_UNUSED) {
			continue;
		}
		struct bt_mesh_msg_ctx ctx = {
			.app_idx = models[3].keys[0],
			.addr = BT_MESH_ADDR_ALL_NODES,
			.send_ttl = BT_MESH_TTL_DEFAULT,
		};
		BT_MESH_MODEL_BUF_DEFINE(buf, OP_ONOFF_SET, 2);

		bt_mesh_model_msg_init(&buf, OP_ONOFF_SET);
		net_buf_simple_add_u8(&buf, tid & 1);
		net_buf_simple_add_u8(&buf, tid);
		printk("Sending OnOff Set: %s\n", onoff_str[tid & 1]);
		tid++;
		err = bt_mesh_model_send(&models[3], &ctx, &buf, NULL, NULL);
		if (err) {
			printk("Sending failed (err %d)\n", err);
		}
	}
	return 0;
}
