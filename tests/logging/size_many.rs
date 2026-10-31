//! An image with many log calls, whose size is measured with and without format strings by
//! `image_checks.py`. Each message is different, as they would be in real code: 240 calls that
//! run once each, with the kind of length and arguments that real ones have.
#![no_std]
#![no_main]

hermes::log_module!(size_many, Debug);

#[inline(never)]
fn all_of_them(value: u32) {
    if value != 12345 {
        hermes::log_error!("channel version 0 is {} after temperature retry", value);
        hermes::log_warn!(
            "interrupt transfer failed 1: code {:#x} on interrupt device overflow",
            value
        );
        hermes::log_info!(
            "pressure 2 now {} with interrupt {} and sensor device",
            value,
            value + 1
        );
        hermes::log_info!("endpoint sensor transfer complete 3");
        hermes::log_debug!("version pressure 4 is {} after offset sensor", value);
        hermes::log_error!("sensor firmware failed 5: code {:#x} on sensor device overflow", value);
        hermes::log_warn!(
            "controller 6 now {} with sensor {} and status timeout",
            value,
            value + 1
        );
        hermes::log_info!("interrupt firmware timeout complete 7");
        hermes::log_info!("timeout transfer 8 is {} after calibration sensor", value);
        hermes::log_debug!(
            "firmware pressure failed 9: code {:#x} on buffer calibration pressure",
            value
        );
        hermes::log_error!(
            "offset 10 now {} with status {} and controller status",
            value,
            value + 1
        );
        hermes::log_warn!("calibration calibration version complete 11");
        hermes::log_info!("device version 12 is {} after reading interrupt", value);
        hermes::log_info!(
            "device controller failed 13: code {:#x} on buffer register firmware",
            value
        );
        hermes::log_debug!(
            "register 14 now {} with temperature {} and transfer status",
            value,
            value + 1
        );
        hermes::log_error!("buffer status device complete 15");
        hermes::log_warn!("sensor interrupt 16 is {} after reading calibration", value);
        hermes::log_info!("version version failed 17: code {:#x} on device buffer buffer", value);
        hermes::log_info!("status 18 now {} with timeout {} and sensor overflow", value, value + 1);
        hermes::log_debug!("firmware timeout device complete 19");
        hermes::log_error!("version register 20 is {} after transfer retry", value);
        hermes::log_warn!("endpoint sensor failed 21: code {:#x} on device status channel", value);
        hermes::log_info!(
            "status 22 now {} with firmware {} and overflow controller",
            value,
            value + 1
        );
        hermes::log_info!("interrupt register version complete 23");
        hermes::log_debug!("status controller 24 is {} after interrupt register", value);
        hermes::log_error!(
            "register sensor failed 25: code {:#x} on firmware firmware endpoint",
            value
        );
        hermes::log_warn!(
            "endpoint 26 now {} with offset {} and transfer endpoint",
            value,
            value + 1
        );
        hermes::log_info!("timeout buffer firmware complete 27");
        hermes::log_info!("temperature firmware 28 is {} after retry reading", value);
        hermes::log_debug!(
            "temperature sensor failed 29: code {:#x} on transfer sensor retry",
            value
        );
        hermes::log_error!(
            "timeout 30 now {} with retry {} and pressure endpoint",
            value,
            value + 1
        );
        hermes::log_warn!("register calibration temperature complete 31");
        hermes::log_info!("retry status 32 is {} after buffer retry", value);
        hermes::log_info!(
            "transfer offset failed 33: code {:#x} on interrupt interrupt pressure",
            value
        );
        hermes::log_debug!(
            "sensor 34 now {} with calibration {} and device offset",
            value,
            value + 1
        );
        hermes::log_error!("overflow retry pressure complete 35");
        hermes::log_warn!("overflow endpoint 36 is {} after controller sensor", value);
        hermes::log_info!("sensor device failed 37: code {:#x} on channel reading buffer", value);
        hermes::log_info!(
            "transfer 38 now {} with status {} and controller firmware",
            value,
            value + 1
        );
        hermes::log_debug!("status transfer timeout complete 39");
        hermes::log_error!("device version 40 is {} after offset controller", value);
        hermes::log_warn!(
            "calibration channel failed 41: code {:#x} on overflow reading calibration",
            value
        );
        hermes::log_info!(
            "temperature 42 now {} with temperature {} and calibration calibration",
            value,
            value + 1
        );
        hermes::log_info!("controller version retry complete 43");
        hermes::log_debug!("firmware reading 44 is {} after version overflow", value);
        hermes::log_error!(
            "transfer buffer failed 45: code {:#x} on endpoint status reading",
            value
        );
        hermes::log_warn!(
            "device 46 now {} with overflow {} and register pressure",
            value,
            value + 1
        );
        hermes::log_info!("version controller version complete 47");
        hermes::log_info!("pressure device 48 is {} after calibration status", value);
        hermes::log_debug!(
            "sensor offset failed 49: code {:#x} on endpoint device calibration",
            value
        );
        hermes::log_error!("sensor 50 now {} with buffer {} and overflow offset", value, value + 1);
        hermes::log_warn!("channel offset controller complete 51");
        hermes::log_info!("pressure device 52 is {} after firmware register", value);
        hermes::log_info!(
            "interrupt firmware failed 53: code {:#x} on timeout temperature reading",
            value
        );
        hermes::log_debug!(
            "temperature 54 now {} with channel {} and buffer buffer",
            value,
            value + 1
        );
        hermes::log_error!("overflow retry offset complete 55");
        hermes::log_warn!("retry register 56 is {} after offset offset", value);
        hermes::log_info!(
            "calibration timeout failed 57: code {:#x} on endpoint interrupt channel",
            value
        );
        hermes::log_info!(
            "version 58 now {} with firmware {} and pressure offset",
            value,
            value + 1
        );
        hermes::log_debug!("controller temperature device complete 59");
        hermes::log_error!("offset pressure 60 is {} after endpoint version", value);
        hermes::log_warn!(
            "temperature version failed 61: code {:#x} on firmware timeout version",
            value
        );
        hermes::log_info!(
            "temperature 62 now {} with retry {} and register calibration",
            value,
            value + 1
        );
        hermes::log_info!("firmware pressure transfer complete 63");
        hermes::log_debug!("reading calibration 64 is {} after sensor endpoint", value);
        hermes::log_error!(
            "temperature controller failed 65: code {:#x} on pressure reading overflow",
            value
        );
        hermes::log_warn!(
            "timeout 66 now {} with version {} and controller buffer",
            value,
            value + 1
        );
        hermes::log_info!("transfer buffer timeout complete 67");
        hermes::log_info!("controller device 68 is {} after firmware calibration", value);
        hermes::log_debug!(
            "retry interrupt failed 69: code {:#x} on offset pressure overflow",
            value
        );
        hermes::log_error!("offset 70 now {} with reading {} and sensor sensor", value, value + 1);
        hermes::log_warn!("endpoint offset transfer complete 71");
        hermes::log_info!("device temperature 72 is {} after temperature offset", value);
        hermes::log_info!(
            "transfer pressure failed 73: code {:#x} on retry overflow endpoint",
            value
        );
        hermes::log_debug!(
            "firmware 74 now {} with interrupt {} and register retry",
            value,
            value + 1
        );
        hermes::log_error!("firmware overflow calibration complete 75");
        hermes::log_warn!("register temperature 76 is {} after retry temperature", value);
        hermes::log_info!(
            "temperature version failed 77: code {:#x} on offset timeout device",
            value
        );
        hermes::log_info!(
            "calibration 78 now {} with reading {} and offset buffer",
            value,
            value + 1
        );
        hermes::log_debug!("version calibration timeout complete 79");
        hermes::log_error!("firmware endpoint 80 is {} after version endpoint", value);
        hermes::log_warn!("timeout timeout failed 81: code {:#x} on sensor timeout device", value);
        hermes::log_info!(
            "temperature 82 now {} with retry {} and firmware temperature",
            value,
            value + 1
        );
        hermes::log_info!("sensor sensor calibration complete 83");
        hermes::log_debug!("interrupt channel 84 is {} after pressure status", value);
        hermes::log_error!(
            "temperature status failed 85: code {:#x} on buffer buffer channel",
            value
        );
        hermes::log_warn!(
            "channel 86 now {} with offset {} and calibration pressure",
            value,
            value + 1
        );
        hermes::log_info!("endpoint calibration channel complete 87");
        hermes::log_info!("firmware reading 88 is {} after offset endpoint", value);
        hermes::log_debug!(
            "overflow buffer failed 89: code {:#x} on calibration controller firmware",
            value
        );
        hermes::log_error!("buffer 90 now {} with reading {} and timeout retry", value, value + 1);
        hermes::log_warn!("transfer controller firmware complete 91");
        hermes::log_info!("transfer firmware 92 is {} after transfer sensor", value);
        hermes::log_info!("offset buffer failed 93: code {:#x} on retry interrupt sensor", value);
        hermes::log_debug!(
            "controller 94 now {} with version {} and sensor reading",
            value,
            value + 1
        );
        hermes::log_error!("version channel version complete 95");
        hermes::log_warn!("retry retry 96 is {} after device version", value);
        hermes::log_info!(
            "buffer endpoint failed 97: code {:#x} on temperature timeout interrupt",
            value
        );
        hermes::log_info!("sensor 98 now {} with buffer {} and status offset", value, value + 1);
        hermes::log_debug!("transfer timeout timeout complete 99");
        hermes::log_error!("interrupt timeout 100 is {} after controller offset", value);
        hermes::log_warn!(
            "endpoint retry failed 101: code {:#x} on timeout reading temperature",
            value
        );
        hermes::log_info!("status 102 now {} with register {} and buffer status", value, value + 1);
        hermes::log_info!("calibration calibration calibration complete 103");
        hermes::log_debug!("buffer transfer 104 is {} after endpoint temperature", value);
        hermes::log_error!("endpoint status failed 105: code {:#x} on version device buffer", value);
        hermes::log_warn!(
            "channel 106 now {} with retry {} and controller overflow",
            value,
            value + 1
        );
        hermes::log_info!("reading interrupt device complete 107");
        hermes::log_info!("status buffer 108 is {} after firmware reading", value);
        hermes::log_debug!(
            "temperature retry failed 109: code {:#x} on pressure retry temperature",
            value
        );
        hermes::log_error!(
            "channel 110 now {} with endpoint {} and temperature transfer",
            value,
            value + 1
        );
        hermes::log_warn!("device controller device complete 111");
        hermes::log_info!("transfer channel 112 is {} after endpoint interrupt", value);
        hermes::log_info!(
            "pressure controller failed 113: code {:#x} on endpoint firmware controller",
            value
        );
        hermes::log_debug!(
            "pressure 114 now {} with calibration {} and retry timeout",
            value,
            value + 1
        );
        hermes::log_error!("firmware sensor overflow complete 115");
        hermes::log_warn!("version sensor 116 is {} after sensor endpoint", value);
        hermes::log_info!(
            "retry overflow failed 117: code {:#x} on buffer calibration channel",
            value
        );
        hermes::log_info!(
            "firmware 118 now {} with overflow {} and retry calibration",
            value,
            value + 1
        );
        hermes::log_debug!("retry transfer buffer complete 119");
        hermes::log_error!("interrupt controller 120 is {} after pressure overflow", value);
        hermes::log_warn!(
            "device overflow failed 121: code {:#x} on calibration pressure sensor",
            value
        );
        hermes::log_info!(
            "pressure 122 now {} with version {} and sensor firmware",
            value,
            value + 1
        );
        hermes::log_info!("channel temperature status complete 123");
        hermes::log_debug!("calibration controller 124 is {} after status register", value);
        hermes::log_error!(
            "offset sensor failed 125: code {:#x} on pressure transfer transfer",
            value
        );
        hermes::log_warn!(
            "register 126 now {} with calibration {} and firmware device",
            value,
            value + 1
        );
        hermes::log_info!("version interrupt pressure complete 127");
        hermes::log_info!("overflow firmware 128 is {} after sensor retry", value);
        hermes::log_debug!(
            "status overflow failed 129: code {:#x} on transfer endpoint status",
            value
        );
        hermes::log_error!(
            "controller 130 now {} with calibration {} and buffer transfer",
            value,
            value + 1
        );
        hermes::log_warn!("status overflow register complete 131");
        hermes::log_info!("device version 132 is {} after controller device", value);
        hermes::log_info!(
            "endpoint version failed 133: code {:#x} on temperature interrupt timeout",
            value
        );
        hermes::log_debug!(
            "calibration 134 now {} with sensor {} and controller channel",
            value,
            value + 1
        );
        hermes::log_error!("retry buffer temperature complete 135");
        hermes::log_warn!("register retry 136 is {} after controller firmware", value);
        hermes::log_info!(
            "channel transfer failed 137: code {:#x} on retry interrupt buffer",
            value
        );
        hermes::log_info!("transfer 138 now {} with status {} and reading retry", value, value + 1);
        hermes::log_debug!("pressure version controller complete 139");
        hermes::log_error!("temperature transfer 140 is {} after sensor buffer", value);
        hermes::log_warn!(
            "buffer temperature failed 141: code {:#x} on device retry endpoint",
            value
        );
        hermes::log_info!(
            "calibration 142 now {} with overflow {} and status overflow",
            value,
            value + 1
        );
        hermes::log_info!("offset retry temperature complete 143");
        hermes::log_debug!("register transfer 144 is {} after status firmware", value);
        hermes::log_error!(
            "buffer calibration failed 145: code {:#x} on firmware retry register",
            value
        );
        hermes::log_warn!(
            "endpoint 146 now {} with timeout {} and device firmware",
            value,
            value + 1
        );
        hermes::log_info!("buffer interrupt retry complete 147");
        hermes::log_info!("timeout retry 148 is {} after endpoint timeout", value);
        hermes::log_debug!(
            "endpoint device failed 149: code {:#x} on offset controller timeout",
            value
        );
        hermes::log_error!(
            "retry 150 now {} with overflow {} and temperature buffer",
            value,
            value + 1
        );
        hermes::log_warn!("transfer version channel complete 151");
        hermes::log_info!("transfer status 152 is {} after buffer channel", value);
        hermes::log_info!(
            "transfer register failed 153: code {:#x} on calibration device timeout",
            value
        );
        hermes::log_debug!(
            "pressure 154 now {} with overflow {} and calibration temperature",
            value,
            value + 1
        );
        hermes::log_error!("timeout device offset complete 155");
        hermes::log_warn!("buffer reading 156 is {} after reading endpoint", value);
        hermes::log_info!(
            "overflow reading failed 157: code {:#x} on interrupt status endpoint",
            value
        );
        hermes::log_info!(
            "transfer 158 now {} with offset {} and retry pressure",
            value,
            value + 1
        );
        hermes::log_debug!("buffer pressure timeout complete 159");
        hermes::log_error!("interrupt transfer 160 is {} after device buffer", value);
        hermes::log_warn!(
            "timeout calibration failed 161: code {:#x} on transfer firmware version",
            value
        );
        hermes::log_info!(
            "device 162 now {} with overflow {} and transfer retry",
            value,
            value + 1
        );
        hermes::log_info!("interrupt version pressure complete 163");
        hermes::log_debug!("reading sensor 164 is {} after sensor interrupt", value);
        hermes::log_error!(
            "device version failed 165: code {:#x} on calibration overflow device",
            value
        );
        hermes::log_warn!("buffer 166 now {} with channel {} and sensor sensor", value, value + 1);
        hermes::log_info!("channel firmware reading complete 167");
        hermes::log_info!("retry channel 168 is {} after temperature transfer", value);
        hermes::log_debug!(
            "sensor reading failed 169: code {:#x} on firmware reading status",
            value
        );
        hermes::log_error!(
            "channel 170 now {} with reading {} and retry pressure",
            value,
            value + 1
        );
        hermes::log_warn!("temperature overflow sensor complete 171");
        hermes::log_info!("retry overflow 172 is {} after transfer device", value);
        hermes::log_info!("retry retry failed 173: code {:#x} on timeout timeout reading", value);
        hermes::log_debug!(
            "version 174 now {} with version {} and buffer register",
            value,
            value + 1
        );
        hermes::log_error!("endpoint firmware status complete 175");
        hermes::log_warn!("firmware controller 176 is {} after firmware overflow", value);
        hermes::log_info!(
            "controller temperature failed 177: code {:#x} on retry endpoint temperature",
            value
        );
        hermes::log_info!("retry 178 now {} with buffer {} and pressure channel", value, value + 1);
        hermes::log_debug!("overflow controller reading complete 179");
        hermes::log_error!("status interrupt 180 is {} after status register", value);
        hermes::log_warn!(
            "offset reading failed 181: code {:#x} on channel firmware reading",
            value
        );
        hermes::log_info!(
            "transfer 182 now {} with channel {} and device transfer",
            value,
            value + 1
        );
        hermes::log_info!("status retry temperature complete 183");
        hermes::log_debug!("temperature calibration 184 is {} after reading device", value);
        hermes::log_error!("retry offset failed 185: code {:#x} on channel retry device", value);
        hermes::log_warn!(
            "pressure 186 now {} with calibration {} and pressure controller",
            value,
            value + 1
        );
        hermes::log_info!("status firmware overflow complete 187");
        hermes::log_info!("status device 188 is {} after version interrupt", value);
        hermes::log_debug!(
            "channel transfer failed 189: code {:#x} on status firmware version",
            value
        );
        hermes::log_error!(
            "status 190 now {} with firmware {} and sensor calibration",
            value,
            value + 1
        );
        hermes::log_warn!("overflow register device complete 191");
        hermes::log_info!("pressure controller 192 is {} after register channel", value);
        hermes::log_info!(
            "temperature reading failed 193: code {:#x} on calibration firmware offset",
            value
        );
        hermes::log_debug!(
            "controller 194 now {} with calibration {} and offset register",
            value,
            value + 1
        );
        hermes::log_error!("offset status status complete 195");
        hermes::log_warn!("pressure channel 196 is {} after offset offset", value);
        hermes::log_info!(
            "version temperature failed 197: code {:#x} on transfer retry interrupt",
            value
        );
        hermes::log_info!(
            "transfer 198 now {} with register {} and device temperature",
            value,
            value + 1
        );
        hermes::log_debug!("reading channel reading complete 199");
        hermes::log_error!("version retry 200 is {} after timeout version", value);
        hermes::log_warn!(
            "register register failed 201: code {:#x} on device calibration transfer",
            value
        );
        hermes::log_info!(
            "endpoint 202 now {} with offset {} and firmware status",
            value,
            value + 1
        );
        hermes::log_info!("sensor channel retry complete 203");
        hermes::log_debug!("channel pressure 204 is {} after buffer controller", value);
        hermes::log_error!(
            "reading pressure failed 205: code {:#x} on firmware retry pressure",
            value
        );
        hermes::log_warn!(
            "overflow 206 now {} with retry {} and temperature version",
            value,
            value + 1
        );
        hermes::log_info!("temperature temperature overflow complete 207");
        hermes::log_info!("controller sensor 208 is {} after version register", value);
        hermes::log_debug!(
            "calibration timeout failed 209: code {:#x} on overflow endpoint interrupt",
            value
        );
        hermes::log_error!(
            "timeout 210 now {} with controller {} and transfer register",
            value,
            value + 1
        );
        hermes::log_warn!("overflow interrupt temperature complete 211");
        hermes::log_info!("overflow sensor 212 is {} after firmware device", value);
        hermes::log_info!(
            "interrupt temperature failed 213: code {:#x} on device endpoint status",
            value
        );
        hermes::log_debug!(
            "version 214 now {} with version {} and controller reading",
            value,
            value + 1
        );
        hermes::log_error!("transfer sensor overflow complete 215");
        hermes::log_warn!("firmware pressure 216 is {} after calibration status", value);
        hermes::log_info!(
            "firmware version failed 217: code {:#x} on firmware calibration status",
            value
        );
        hermes::log_info!(
            "controller 218 now {} with firmware {} and status controller",
            value,
            value + 1
        );
        hermes::log_debug!("version calibration transfer complete 219");
        hermes::log_error!("status transfer 220 is {} after version channel", value);
        hermes::log_warn!(
            "buffer retry failed 221: code {:#x} on sensor controller version",
            value
        );
        hermes::log_info!(
            "reading 222 now {} with register {} and controller device",
            value,
            value + 1
        );
        hermes::log_info!("sensor temperature temperature complete 223");
        hermes::log_debug!("retry transfer 224 is {} after retry register", value);
        hermes::log_error!(
            "offset device failed 225: code {:#x} on transfer pressure interrupt",
            value
        );
        hermes::log_warn!(
            "register 226 now {} with channel {} and controller channel",
            value,
            value + 1
        );
        hermes::log_info!("buffer retry register complete 227");
        hermes::log_info!("calibration controller 228 is {} after retry status", value);
        hermes::log_debug!(
            "controller retry failed 229: code {:#x} on controller offset interrupt",
            value
        );
        hermes::log_error!(
            "overflow 230 now {} with interrupt {} and device controller",
            value,
            value + 1
        );
        hermes::log_warn!("temperature channel overflow complete 231");
        hermes::log_info!("sensor pressure 232 is {} after retry channel", value);
        hermes::log_info!(
            "pressure device failed 233: code {:#x} on buffer sensor temperature",
            value
        );
        hermes::log_debug!(
            "controller 234 now {} with endpoint {} and reading firmware",
            value,
            value + 1
        );
        hermes::log_error!("firmware controller register complete 235");
        hermes::log_warn!("firmware controller 236 is {} after pressure retry", value);
        hermes::log_info!(
            "buffer interrupt failed 237: code {:#x} on reading overflow temperature",
            value
        );
        hermes::log_info!(
            "device 238 now {} with pressure {} and transfer calibration",
            value,
            value + 1
        );
        hermes::log_debug!("interrupt device pressure complete 239");
    }
}

fn entry() {
    all_of_them(core::hint::black_box(0));
    #[cfg(CONFIG_LOG)]
    hermes::log::flush();
    hermes::println!("done");
    {
        use hermes::Arch;
        hermes::Cpu::exit(hermes::ExitCode::Success);
    }
}

hermes::main!(entry);
