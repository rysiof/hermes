//! Checks that app-level Kconfig and devicetree settings reach compiled code.
#![no_std]
#![no_main]

hermes::ktest! {
    fn kconfig_consts_follow_prj_conf() {
        assert!(!hermes_config::ASSERT);
        assert_eq!(hermes_config::MAIN_STACK_SIZE, 8192);
    }

    fn kconfig_cfgs_follow_prj_conf() {
        assert!(!cfg!(CONFIG_ASSERT));
    }

    fn devicetree_overlay_is_visible() {
        use hermes_dt::labels::test_node as node;
        assert_eq!(node::VALUE, 42);
        assert_eq!(node::NAME_STRING, "from overlay");
        assert!(node::FLAG);
        assert_eq!(node::CELLS, [1, 2, 3]);
    }

    fn devicetree_chosen_console_has_a_register_block() {
        assert!(hermes_dt::chosen::console::REG_SIZE > 0);
    }
}

hermes::ktest_main!("config");
