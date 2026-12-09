/*
 * An L2CAP LE credit-based channel server, PSM 0x29, on Zephyr's own host and controller: it takes SDUs of up to
 * 256 bytes, segmented by the peer to its MPS, and sends each back, segmented to the peer's. It's the other end of
 * Hermes's tests/bluetooth:l2cap_central_test, docs/DESIGN.md §7.73, and prints what it got for the transcript.
 *
 * SPDX-License-Identifier: Apache-2.0
 */

#include <string.h>
#include <zephyr/kernel.h>
#include <zephyr/sys/printk.h>
#include <zephyr/bluetooth/bluetooth.h>
#include <zephyr/bluetooth/conn.h>
#include <zephyr/bluetooth/l2cap.h>

#define PSM      0x29
#define ECHO_MTU 256

NET_BUF_POOL_FIXED_DEFINE(rx_pool, 2, BT_L2CAP_SDU_BUF_SIZE(ECHO_MTU), 8, NULL);
NET_BUF_POOL_FIXED_DEFINE(tx_pool, 2, BT_L2CAP_SDU_BUF_SIZE(ECHO_MTU), CONFIG_BT_CONN_TX_USER_DATA_SIZE,
			  NULL);

static struct bt_l2cap_le_chan echo_chan;
static uint8_t pending[ECHO_MTU];
static uint16_t pending_len;
static struct k_work echo_work;

static void echo(struct k_work *work)
{
	struct net_buf *buf = net_buf_alloc(&tx_pool, K_FOREVER);

	net_buf_reserve(buf, BT_L2CAP_SDU_CHAN_SEND_RESERVE);
	net_buf_add_mem(buf, pending, pending_len);
	int err = bt_l2cap_chan_send(&echo_chan.chan, buf);

	if (err < 0) {
		printk("Echo failed: %d\n", err);
		net_buf_unref(buf);
	}
}

static struct net_buf *alloc_buf(struct bt_l2cap_chan *chan)
{
	return net_buf_alloc(&rx_pool, K_FOREVER);
}

static int recv(struct bt_l2cap_chan *chan, struct net_buf *buf)
{
	uint32_t sum = 0;

	for (uint16_t i = 0; i < buf->len; i++) {
		sum += buf->data[i];
	}
	printk("Received %u bytes, sum %u\n", buf->len, sum);
	memcpy(pending, buf->data, buf->len);
	pending_len = buf->len;
	k_work_submit(&echo_work);
	return 0;
}

static void chan_connected(struct bt_l2cap_chan *chan)
{
	struct bt_l2cap_le_chan *le = BT_L2CAP_LE_CHAN(chan);

	printk("L2CAP channel connected: peer MTU %u MPS %u, ours MTU %u MPS %u\n", le->tx.mtu, le->tx.mps,
	       le->rx.mtu, le->rx.mps);
}

static void chan_disconnected(struct bt_l2cap_chan *chan)
{
	printk("L2CAP channel disconnected\n");
}

static struct bt_l2cap_chan_ops ops = {
	.alloc_buf = alloc_buf,
	.recv = recv,
	.connected = chan_connected,
	.disconnected = chan_disconnected,
};

static int accept(struct bt_conn *conn, struct bt_l2cap_server *server, struct bt_l2cap_chan **chan)
{
	memset(&echo_chan, 0, sizeof(echo_chan));
	echo_chan.chan.ops = &ops;
	echo_chan.rx.mtu = ECHO_MTU;
	*chan = &echo_chan.chan;
	printk("L2CAP channel accepted\n");
	return 0;
}

static struct bt_l2cap_server server = {
	.psm = PSM,
	.sec_level = BT_SECURITY_L1,
	.accept = accept,
};

static const struct bt_data ad[] = {
	BT_DATA_BYTES(BT_DATA_FLAGS, (BT_LE_AD_GENERAL | BT_LE_AD_NO_BREDR)),
	BT_DATA(BT_DATA_NAME_COMPLETE, CONFIG_BT_DEVICE_NAME, sizeof(CONFIG_BT_DEVICE_NAME) - 1),
};

static void connected(struct bt_conn *conn, uint8_t err)
{
	if (err) {
		printk("Connection failed (err 0x%02x)\n", err);
	} else {
		printk("Connected\n");
	}
}

static void disconnected(struct bt_conn *conn, uint8_t reason)
{
	printk("Disconnected (reason 0x%02x)\n", reason);
}

BT_CONN_CB_DEFINE(conn_callbacks) = {
	.connected = connected,
	.disconnected = disconnected,
};

int main(void)
{
	k_work_init(&echo_work, echo);
	int err = bt_enable(NULL);

	if (err) {
		printk("Bluetooth init failed: %d\n", err);
		return 0;
	}
	err = bt_l2cap_server_register(&server);
	if (err) {
		printk("L2CAP server registration failed: %d\n", err);
		return 0;
	}
	printk("L2CAP server registered, PSM %u\n", PSM);
	err = bt_le_adv_start(BT_LE_ADV_CONN_FAST_1, ad, ARRAY_SIZE(ad), NULL, 0);
	if (err) {
		printk("Advertising failed to start (err %d)\n", err);
	} else {
		printk("Advertising successfully started\n");
	}
	return 0;
}
