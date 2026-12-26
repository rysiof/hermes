//! LoRaWAN 1.0.x's MAC for an end device of class A (LoRaWAN 1.0.3 Specification, LoRa Alliance), EU868, with
//! nothing to do with a radio: frames to send come out, frames heard in the receive windows go in, and the windows'
//! times are worked out from the time an uplink went. `hermes::lorawan` puts a radio under it.
//!
//! After Zephyr's `subsys/lorawan` (its native stack and loramac-node's). Here:
//!
//! - Over-the-air activation: a JoinRequest with a DevNonce never used before, its MIC by AES-CMAC under the AppKey;
//!   the JoinAccept decrypted (AES encryption undoes the network server's decryption), its MIC checked, and the
//!   session keys derived from it (§6.2.5).
//! - Data frames both ways: FRMPayload encrypted by AES's counter blocks, under the AppSKey or, on port 0, the
//!   NwkSKey; MIC by AES-CMAC over B0 and the frame (§4.3, §4.4). A downlink's MIC is checked before anything of it is
//!   read, and its FCnt has to be past the last (16 bits of it sent, kept as 32, §4.3.1.5).
//! - Confirmed frames: a confirmed downlink is acknowledged in the next uplink's FCtrl.
//! - ADR basics (§4.3.1.1, §5.3): LinkADRReq's data rate, TX power and channel mask taken and answered with
//!   LinkADRAns; ADRACKReq set after ADR_ACK_LIMIT uplinks with no downlink, and the data rate stepped down every
//!   ADR_ACK_DELAY after that.
//! - Class A's windows (§3.3): RX1 RECEIVE_DELAY1 after an uplink and RX2 a second later, JOIN_ACCEPT_DELAY1 and 2 for
//!   a join, RX1's delay from the JoinAccept's RxDelay.

#[cfg(test)]
mod tests;

use crate::aes::encrypt_block;
use crate::cmac::aes_cmac;
use zeroize::Zeroize;

const MTYPE_JOIN_REQUEST: u8 = 0b000;
const MTYPE_JOIN_ACCEPT: u8 = 0b001;
const MTYPE_UNCONFIRMED_UP: u8 = 0b010;
const MTYPE_UNCONFIRMED_DOWN: u8 = 0b011;
const MTYPE_CONFIRMED_UP: u8 = 0b100;
const MTYPE_CONFIRMED_DOWN: u8 = 0b101;
/// LoRaWAN R1 in MHDR's major bits.
const MAJOR: u8 = 0;

const FCTRL_ADR: u8 = 0x80;
const FCTRL_ADR_ACK_REQ: u8 = 0x40;
const FCTRL_ACK: u8 = 0x20;

const CID_LINK_ADR: u8 = 0x03;

/// Class A's times, in milliseconds (§3.3, and the regional parameters' EU868 defaults).
pub const RECEIVE_DELAY1: u64 = 1_000;
pub const JOIN_ACCEPT_DELAY1: u64 = 5_000;
pub const JOIN_ACCEPT_DELAY2: u64 = 6_000;
pub const ADR_ACK_LIMIT: u32 = 64;
pub const ADR_ACK_DELAY: u32 = 32;
/// The most a frame is.
pub const MAX_FRAME: usize = 255;
/// EU868's data rates DR0 (SF12) to DR5 (SF7), and TX powers 0 to 7.
pub const MAX_DATA_RATE: u8 = 5;
pub const MAX_TX_POWER: u8 = 7;
/// The channels there are: EU868's three join channels, as no NewChannelReq is taken to add more.
pub const DEFINED_CHANNELS: u16 = 0x0007;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoraError {
    /// Not a frame of this end's, or cut short.
    Malformed,
    /// Its MIC is wrong.
    BadMic,
    /// A downlink FCnt not past the last.
    Replay,
    /// Not joined yet, or a JoinAccept when none was asked for.
    NotJoined,
    /// Too long for a frame.
    TooLong,
    /// Every DevNonce's been used: a device has to be given a new AppKey.
    NoncesUsedUp,
}

/// What an end device is given to join with.
#[derive(Clone)]
pub struct Identity {
    pub dev_eui: [u8; 8],
    pub join_eui: [u8; 8],
    pub app_key: [u8; 16],
}

/// What a join made.
struct Session {
    dev_addr: u32,
    nwk_s_key: [u8; 16],
    app_s_key: [u8; 16],
    rx1_delay: u64,
    rx2_data_rate: u8,
    rx1_dr_offset: u8,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.nwk_s_key.zeroize();
        self.app_s_key.zeroize();
    }
}

/// What a downlink was.
#[derive(Debug, PartialEq, Eq)]
pub struct Downlink<'f> {
    /// The application's, 1 to 223, if there was a payload for it. Port 0's is MAC commands, which are taken here.
    pub port: Option<u8>,
    /// Decrypted in place. Nothing, if it was MAC commands.
    pub payload: &'f [u8],
    pub confirmed: bool,
    /// The network acknowledged this end's last confirmed uplink.
    pub ack: bool,
    pub fcnt: u32,
}

/// When the windows after an uplink open, from the uplink's end.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Windows {
    pub rx1: u64,
    pub rx2: u64,
}

/// An end device's MAC.
pub struct Device {
    identity: Identity,
    session: Option<Session>,
    /// The last DevNonce used: they go up, so none is used twice (LoRaWAN 1.0.4 makes it a counter; 1.0.3 asks for
    /// one never used before, which a counter is).
    dev_nonce: u16,
    nonce_used: bool,
    pending_join: bool,
    fcnt_up: u32,
    fcnt_down: Option<u32>,
    /// A confirmed downlink to acknowledge.
    ack_pending: bool,
    /// MAC commands' answers for the next uplink's FOpts.
    fopts: [u8; 15],
    fopts_length: usize,
    pub adr: bool,
    adr_ack_count: u32,
    data_rate: u8,
    tx_power: u8,
    channel_mask: u16,
}

/// AES-CMAC's first four bytes, the MIC.
fn mic(key: &[u8; 16], data: &[u8]) -> [u8; 4] {
    aes_cmac(key, data)[..4].try_into().unwrap()
}

/// FRMPayload's encryption (§4.3.3.1), which is also its decryption.
fn crypt_payload(key: &[u8; 16], uplink: bool, dev_addr: u32, fcnt: u32, data: &mut [u8]) {
    for (i, chunk) in data.chunks_mut(16).enumerate() {
        let mut a = [0u8; 16];
        a[0] = 0x01;
        a[5] = u8::from(!uplink);
        a[6..10].copy_from_slice(&dev_addr.to_le_bytes());
        a[10..14].copy_from_slice(&fcnt.to_le_bytes());
        a[15] = (i + 1) as u8;
        let s = encrypt_block(key, &a);
        for (byte, key) in chunk.iter_mut().zip(s) {
            *byte ^= key;
        }
    }
}

/// A data frame's MIC (§4.4): over B0 and the frame.
fn frame_mic(key: &[u8; 16], uplink: bool, dev_addr: u32, fcnt: u32, frame: &[u8]) -> Result<[u8; 4], LoraError> {
    if frame.len() > MAX_FRAME {
        return Err(LoraError::TooLong);
    }
    let mut message = [0u8; 16 + MAX_FRAME];
    message[0] = 0x49;
    message[5] = u8::from(!uplink);
    message[6..10].copy_from_slice(&dev_addr.to_le_bytes());
    message[10..14].copy_from_slice(&fcnt.to_le_bytes());
    message[15] = frame.len() as u8;
    message[16..16 + frame.len()].copy_from_slice(frame);
    Ok(mic(key, &message[..16 + frame.len()]))
}

impl Device {
    /// A device that's never joined, whose last DevNonce was `last_dev_nonce` (kept across resets, as a nonce must
    /// never be used twice).
    pub fn new(identity: Identity, last_dev_nonce: Option<u16>) -> Self {
        Self {
            identity,
            session: None,
            dev_nonce: last_dev_nonce.unwrap_or(0),
            nonce_used: last_dev_nonce.is_some(),
            pending_join: false,
            fcnt_up: 0,
            fcnt_down: None,
            ack_pending: false,
            fopts: [0; 15],
            fopts_length: 0,
            adr: true,
            adr_ack_count: 0,
            data_rate: 0,
            tx_power: 0,
            channel_mask: DEFINED_CHANNELS,
        }
    }

    pub fn is_joined(&self) -> bool {
        self.session.is_some()
    }

    pub fn dev_addr(&self) -> Option<u32> {
        self.session.as_ref().map(|session| session.dev_addr)
    }

    /// The last DevNonce used, to keep.
    pub fn last_dev_nonce(&self) -> u16 {
        self.dev_nonce
    }

    pub fn fcnt_up(&self) -> u32 {
        self.fcnt_up
    }

    pub fn data_rate(&self) -> u8 {
        self.data_rate
    }

    pub fn tx_power(&self) -> u8 {
        self.tx_power
    }

    pub fn channel_mask(&self) -> u16 {
        self.channel_mask
    }

    /// A JoinRequest (§6.2.4) into `out`, with the next DevNonce: its length, and when its windows open.
    pub fn join_request(&mut self, out: &mut [u8; 23]) -> Result<Windows, LoraError> {
        if self.nonce_used {
            self.dev_nonce = self.dev_nonce.checked_add(1).ok_or(LoraError::NoncesUsedUp)?;
        }
        self.nonce_used = true;
        out[0] = (MTYPE_JOIN_REQUEST << 5) | MAJOR;
        out[1..9].copy_from_slice(&reversed(&self.identity.join_eui));
        out[9..17].copy_from_slice(&reversed(&self.identity.dev_eui));
        out[17..19].copy_from_slice(&self.dev_nonce.to_le_bytes());
        let mic = mic(&self.identity.app_key, &out[..19]);
        out[19..].copy_from_slice(&mic);
        self.pending_join = true;
        Ok(Windows {
            rx1: JOIN_ACCEPT_DELAY1,
            rx2: JOIN_ACCEPT_DELAY2,
        })
    }

    /// A JoinAccept heard in a join's window, decrypted in place: the session, if it's right.
    pub fn join_accept(&mut self, frame: &mut [u8]) -> Result<(), LoraError> {
        if !self.pending_join {
            return Err(LoraError::NotJoined);
        }
        if (frame.len() != 17 && frame.len() != 33) || frame[0] >> 5 != MTYPE_JOIN_ACCEPT {
            return Err(LoraError::Malformed);
        }
        // The network server encrypted it with AES's decryption, so encryption undoes it (§6.2.5).
        for block in frame[1..].chunks_mut(16) {
            let plain = encrypt_block(&self.identity.app_key, &(&*block).try_into().unwrap());
            block.copy_from_slice(&plain);
        }
        let length = frame.len();
        if !crate::ct::eq(&mic(&self.identity.app_key, &frame[..length - 4]), &frame[length - 4..]) {
            return Err(LoraError::BadMic);
        }
        let app_nonce = &frame[1..4];
        let net_id = &frame[4..7];
        let dev_addr = u32::from_le_bytes(frame[7..11].try_into().unwrap());
        let dl_settings = frame[11];
        let rx_delay = frame[12] & 0x0f;
        let derive = |kind: u8| {
            let mut block = [0u8; 16];
            block[0] = kind;
            block[1..4].copy_from_slice(app_nonce);
            block[4..7].copy_from_slice(net_id);
            block[7..9].copy_from_slice(&self.dev_nonce.to_le_bytes());
            encrypt_block(&self.identity.app_key, &block)
        };
        self.session = Some(Session {
            dev_addr,
            nwk_s_key: derive(0x01),
            app_s_key: derive(0x02),
            // 0 means 1 second (§5.7).
            rx1_delay: u64::from(rx_delay.max(1)) * 1000,
            rx2_data_rate: dl_settings & 0x0f,
            rx1_dr_offset: (dl_settings >> 4) & 0x07,
        });
        self.pending_join = false;
        self.fcnt_up = 0;
        self.fcnt_down = None;
        self.ack_pending = false;
        self.fopts_length = 0;
        self.adr_ack_count = 0;
        Ok(())
    }

    /// RX2's data rate, and RX1's offset from the uplink's, from the JoinAccept.
    pub fn rx_settings(&self) -> Option<(u8, u8)> {
        self.session.as_ref().map(|s| (s.rx2_data_rate, s.rx1_dr_offset))
    }

    /// An uplink of `payload` on `port` (1 to 223), confirmed or not, into `out`: its length, and its windows.
    pub fn uplink(
        &mut self,
        port: u8,
        payload: &[u8],
        confirmed: bool,
        out: &mut [u8; MAX_FRAME],
    ) -> Result<(usize, Windows), LoraError> {
        let session = self.session.as_ref().ok_or(LoraError::NotJoined)?;
        if !(1..=223).contains(&port) {
            return Err(LoraError::Malformed);
        }
        let length = 1 + 7 + self.fopts_length + 1 + payload.len() + 4;
        if length > MAX_FRAME {
            return Err(LoraError::TooLong);
        }
        let mtype = if confirmed {
            MTYPE_CONFIRMED_UP
        } else {
            MTYPE_UNCONFIRMED_UP
        };
        out[0] = (mtype << 5) | MAJOR;
        out[1..5].copy_from_slice(&session.dev_addr.to_le_bytes());
        let mut fctrl = self.fopts_length as u8;
        if self.adr {
            fctrl |= FCTRL_ADR;
            // No downlink for ADR_ACK_LIMIT uplinks: ask the network to say it's there (§4.3.1.1).
            if self.adr_ack_count >= ADR_ACK_LIMIT {
                fctrl |= FCTRL_ADR_ACK_REQ;
            }
        }
        if self.ack_pending {
            fctrl |= FCTRL_ACK;
        }
        out[5] = fctrl;
        out[6..8].copy_from_slice(&(self.fcnt_up as u16).to_le_bytes());
        out[8..8 + self.fopts_length].copy_from_slice(&self.fopts[..self.fopts_length]);
        let at = 8 + self.fopts_length;
        out[at] = port;
        out[at + 1..at + 1 + payload.len()].copy_from_slice(payload);
        crypt_payload(
            &session.app_s_key,
            true,
            session.dev_addr,
            self.fcnt_up,
            &mut out[at + 1..at + 1 + payload.len()],
        );
        let mic = frame_mic(
            &session.nwk_s_key,
            true,
            session.dev_addr,
            self.fcnt_up,
            &out[..length - 4],
        )?;
        out[length - 4..length].copy_from_slice(&mic);
        let rx1 = session.rx1_delay;
        self.fcnt_up += 1;
        self.ack_pending = false;
        self.fopts_length = 0;
        if self.adr {
            self.adr_ack_count += 1;
            // Past the limit and every ADR_ACK_DELAY after it, unheard: one data rate down (§4.3.1.1).
            if self.adr_ack_count > ADR_ACK_LIMIT && (self.adr_ack_count - ADR_ACK_LIMIT).is_multiple_of(ADR_ACK_DELAY)
            {
                self.data_rate = self.data_rate.saturating_sub(1);
            }
        }
        Ok((length, Windows { rx1, rx2: rx1 + 1000 }))
    }

    /// A downlink heard in a window: its MIC and FCnt checked before anything else is read, then its MAC commands
    /// taken and its payload decrypted in place.
    pub fn downlink<'f>(&mut self, frame: &'f mut [u8]) -> Result<Downlink<'f>, LoraError> {
        let session = self.session.as_ref().ok_or(LoraError::NotJoined)?;
        let length = frame.len();
        if length < 12 {
            return Err(LoraError::Malformed);
        }
        let mtype = frame[0] >> 5;
        if mtype != MTYPE_UNCONFIRMED_DOWN && mtype != MTYPE_CONFIRMED_DOWN {
            return Err(LoraError::Malformed);
        }
        if u32::from_le_bytes(frame[1..5].try_into().unwrap()) != session.dev_addr {
            return Err(LoraError::Malformed);
        }
        // The 16 bits sent, made 32 by the nearest past the last (§4.3.1.5).
        let low = u32::from(u16::from_le_bytes(frame[6..8].try_into().unwrap()));
        let fcnt = match self.fcnt_down {
            None => low,
            Some(last) => {
                let candidate = (last & 0xffff_0000) | low;
                if candidate <= last {
                    candidate + 0x1_0000
                } else {
                    candidate
                }
            }
        };
        let mic = frame_mic(&session.nwk_s_key, false, session.dev_addr, fcnt, &frame[..length - 4])?;
        if !crate::ct::eq(&mic, &frame[length - 4..]) {
            // Authentic for the counter as it was sent, not past the last: a replay, and as such no further use.
            if let Some(last) = self.fcnt_down {
                let same = (last & 0xffff_0000) | low;
                let mic = frame_mic(&session.nwk_s_key, false, session.dev_addr, same, &frame[..length - 4])?;
                if same <= last && crate::ct::eq(&mic, &frame[length - 4..]) {
                    return Err(LoraError::Replay);
                }
            }
            return Err(LoraError::BadMic);
        }
        let fctrl = frame[5];
        let fopts_length = usize::from(fctrl & 0x0f);
        if 8 + fopts_length > length - 4 {
            return Err(LoraError::Malformed);
        }
        // MAC commands in FOpts and on port 0 both: the frame is discarded (§4.3.1.6).
        if fopts_length > 0 && 8 + fopts_length < length - 4 && frame[8 + fopts_length] == 0 {
            return Err(LoraError::Malformed);
        }
        self.fcnt_down = Some(fcnt);
        // Any downlink says the network's there.
        self.adr_ack_count = 0;
        let confirmed = mtype == MTYPE_CONFIRMED_DOWN;
        self.ack_pending = confirmed;
        let (dev_addr, nwk, app) = (session.dev_addr, session.nwk_s_key, session.app_s_key);
        let mut fopts = [0u8; 15];
        fopts[..fopts_length].copy_from_slice(&frame[8..8 + fopts_length]);
        let rest = 8 + fopts_length;
        let (port, payload) = if rest < length - 4 {
            let port = frame[rest];
            let payload = &mut frame[rest + 1..length - 4];
            let key = if port == 0 { &nwk } else { &app };
            crypt_payload(key, false, dev_addr, fcnt, payload);
            (Some(port), &*payload)
        } else {
            (None, &frame[length - 4..length - 4])
        };
        self.mac_commands(&fopts[..fopts_length]);
        if port == Some(0) {
            // MAC commands in the payload, which only port 0 has.
            let mut commands = [0u8; MAX_FRAME];
            commands[..payload.len()].copy_from_slice(payload);
            self.mac_commands(&commands[..payload.len()]);
        }
        let for_application = port.filter(|&port| port != 0);
        Ok(Downlink {
            port: for_application,
            payload: if for_application.is_some() { payload } else { &[] },
            confirmed,
            ack: fctrl & FCTRL_ACK != 0,
            fcnt,
        })
    }

    /// MAC commands from the network: LinkADRReq taken; anything else this end doesn't know stops the rest, as its
    /// length can't be known (§5).
    fn mac_commands(&mut self, mut commands: &[u8]) {
        while let Some(&cid) = commands.first() {
            match cid {
                CID_LINK_ADR if commands.len() >= 5 => {
                    let data_rate = commands[1] >> 4;
                    let tx_power = commands[1] & 0x0f;
                    let mask = u16::from_le_bytes([commands[2], commands[3]]);
                    let control = (commands[4] >> 4) & 0x07;
                    // Each part's acknowledged only if it can be done, and none is done unless all can (§5.3).
                    let power_ok = tx_power <= MAX_TX_POWER || tx_power == 0x0f;
                    let rate_ok = data_rate <= MAX_DATA_RATE || data_rate == 0x0f;
                    // EU868's ChMaskCntl (Regional Parameters RP002 §5.1.5): 0, the mask is of channels 0 to 15,
                    // and may only turn on channels there are; 6, every channel there is is on, whatever the mask;
                    // anything else is refused.
                    let (mask_ok, mask) = match control {
                        0 => (mask != 0 && mask & !DEFINED_CHANNELS == 0, mask),
                        6 => (true, DEFINED_CHANNELS),
                        _ => (false, mask),
                    };
                    if power_ok && rate_ok && mask_ok {
                        if data_rate != 0x0f {
                            self.data_rate = data_rate;
                        }
                        if tx_power != 0x0f {
                            self.tx_power = tx_power;
                        }
                        self.channel_mask = mask;
                    }
                    let status = u8::from(mask_ok) | (u8::from(rate_ok) << 1) | (u8::from(power_ok) << 2);
                    if self.fopts_length + 2 <= self.fopts.len() {
                        self.fopts[self.fopts_length] = CID_LINK_ADR;
                        self.fopts[self.fopts_length + 1] = status;
                        self.fopts_length += 2;
                    }
                    commands = &commands[5..];
                }
                _ => return,
            }
        }
    }
}

/// An EUI as LoRaWAN sends it: least significant byte first.
fn reversed(eui: &[u8; 8]) -> [u8; 8] {
    let mut out = *eui;
    out.reverse();
    out
}
