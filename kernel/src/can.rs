//! CAN, as Zephyr's class: find a controller by its devicetree label, and use it through `CanController`.
//!
//! ```ignore
//! let can = hermes::can::get("can0").unwrap();
//! can.set_bitrate(500_000)?;
//! can.add_rx_filter(Filter::exact(Id::Standard(0x123)), on_frame, 0)?;
//! can.start()?;
//! can.send(&Frame::data(Id::Standard(0x123), &[1, 2, 3])?)?;
//! ```

use hermes_drivers::can::CanRef;
pub use hermes_kcore::can::{
    CanController, CanError, ErrorCounts, Filter, FilterId, Frame, Id, MAX_FILTERS, Mode, RxHandler, State, Timing,
    calc_timing,
};
pub use hermes_kcore::can::{Capabilities, MAX_DATA, MAX_FD_DATA, dlc_to_len, fd_len_at_least, len_to_dlc};

/// The controller with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<CanRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<CanRef>().copied())?
}

#[cfg(CONFIG_CAN_KVASER_PCI)]
macro_rules! connect_kvaser {
    ($node:ident) => {
        $crate::irq_connect_shared!(
            hermes_dt::nodes::$node,
            hermes_drivers::can::kvaser::$node::on_interrupt,
            0
        );
    };
}

#[cfg(CONFIG_CAN_KVASER_PCI)]
hermes_dt::dt_foreach_okay_kvaser_pcican!(connect_kvaser);

#[cfg(CONFIG_CAN_XLNX)]
macro_rules! connect_xlnx {
    ($node:ident) => {
        $crate::irq_connect!(
            hermes_dt::nodes::$node,
            hermes_drivers::can::xlnx::$node::on_interrupt
        );
    };
}

#[cfg(CONFIG_CAN_XLNX)]
hermes_dt::dt_foreach_okay_xlnx_zynqmp_can_1_0!(connect_xlnx);

#[cfg(CONFIG_CAN_XLNX_CANFD)]
macro_rules! connect_xlnx_canfd {
    ($node:ident) => {
        $crate::irq_connect!(
            hermes_dt::nodes::$node,
            hermes_drivers::can::xlnx_canfd::$node::on_interrupt
        );
    };
}

#[cfg(CONFIG_CAN_XLNX_CANFD)]
hermes_dt::dt_foreach_okay_xlnx_canfd_2_0!(connect_xlnx_canfd);
