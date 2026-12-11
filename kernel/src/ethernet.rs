//! The interrupts of Ethernet controllers that have them, connected at boot. What they do is wake whoever's
//! been given to the device's `set_wake`, which is the network stack's thread when the device is attached.

#[cfg(CONFIG_ETH_E1000E)]
macro_rules! connect_e1000e {
    ($node:ident) => {
        $crate::irq_connect_shared!(
            hermes_dt::nodes::$node,
            hermes_drivers::ethernet::intel::$node::on_interrupt,
            0
        );
    };
}

#[cfg(CONFIG_ETH_E1000E)]
hermes_dt::dt_foreach_okay_intel_e1000e!(connect_e1000e);

#[cfg(CONFIG_ETH_E1000)]
macro_rules! connect_e1000 {
    ($node:ident) => {
        $crate::irq_connect_shared!(
            hermes_dt::nodes::$node,
            hermes_drivers::ethernet::intel::$node::on_interrupt,
            0
        );
    };
}

#[cfg(CONFIG_ETH_E1000)]
hermes_dt::dt_foreach_okay_intel_e1000!(connect_e1000);

#[cfg(CONFIG_ETH_IGB)]
macro_rules! connect_igb {
    ($node:ident) => {
        $crate::irq_connect_shared!(
            hermes_dt::nodes::$node,
            hermes_drivers::ethernet::intel::$node::on_interrupt,
            0
        );
    };
}

#[cfg(CONFIG_ETH_IGB)]
hermes_dt::dt_foreach_okay_intel_igb!(connect_igb);

#[cfg(CONFIG_ETH_XLNX_GEM)]
macro_rules! connect_gem {
    ($node:ident) => {
        $crate::irq_connect_shared!(
            hermes_dt::nodes::$node,
            hermes_drivers::ethernet::gem::$node::on_interrupt,
            0
        );
    };
}

#[cfg(CONFIG_ETH_XLNX_GEM)]
hermes_dt::dt_foreach_okay_cdns_gem!(connect_gem);

#[cfg(CONFIG_ETH_SMSC911X)]
macro_rules! connect_smsc911x {
    ($node:ident) => {
        $crate::irq_connect_shared!(
            hermes_dt::nodes::$node,
            hermes_drivers::ethernet::smsc911x::$node::on_interrupt,
            0
        );
    };
}

#[cfg(CONFIG_ETH_SMSC911X)]
hermes_dt::dt_foreach_okay_smsc_lan9220!(connect_smsc911x);

#[cfg(CONFIG_ETH_STELLARIS)]
macro_rules! connect_stellaris {
    ($node:ident) => {
        $crate::irq_connect_shared!(
            hermes_dt::nodes::$node,
            hermes_drivers::ethernet::stellaris::$node::on_interrupt,
            0
        );
    };
}

#[cfg(CONFIG_ETH_STELLARIS)]
hermes_dt::dt_foreach_okay_ti_stellaris_ethernet!(connect_stellaris);
