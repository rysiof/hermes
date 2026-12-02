//
// The nRF52840's CCM, AES-CCM for Bluetooth LE's link-layer encryption, which Renode 1.17.0 hasn't got: so that
// Zephyr's own controller can encrypt on Renode, against Hermes's, whose CCM is in software. See docs/DESIGN.md
// §7.67. Written from the nRF52840's product specification, 6.6, and Vol 6 Part E of the Core Specification, and
// held to its sample data, Vol 6 Part C 1, by tools/qemu_runner:renode_ccm_test. Renode compiles it at run time:
// `include @NRF52840_CCM.cs`.
//
// What it does, as the chip's does, in Bluetooth's "extended" length mode, with the packet in RAM as S0, LENGTH and
// an S1 byte the radio's S1INCLUDE puts there:
// - KSGEN takes CNFPTR's 33 bytes, the session key (most significant byte first, as AES takes it), the 39-bit packet
//   counter, the direction bit and the IV, and makes the nonce. ENDKSGEN, then CRYPT at once by the SHORTS bit.
// - CRYPT, encrypting, reads INPTR's packet and writes OUTPTR's, its payload encrypted and the MIC after it, LENGTH
//   four more; decrypting, the other way, with MICSTATUS saying whether the MIC was right. An empty PDU is copied
//   as it is. ENDCRYPT, or ERROR for a packet too short to have a MIC.
//
// What differs: it's done the moment it's asked, where the chip's keeps pace with the radio, as Renode's RADIO puts a
// received packet in RAM whole before its ADDRESS event, which the PPI's channel 25 turns into CRYPT. RATEOVERRIDE,
// MAXPACKETSIZE and the data rate are kept but change nothing. The AAR, which shares its address, has its registers
// but resolves nothing: an address is NOTRESOLVED.
//

using System;
using System.Security.Cryptography;

using Antmicro.Renode.Core;
using Antmicro.Renode.Core.Structure.Registers;
using Antmicro.Renode.Logging;

namespace Antmicro.Renode.Peripherals.Miscellaneous
{
    public sealed class NRF52840_CCM : BasicDoubleWordPeripheral, IKnownSize, INRFEventProvider
    {
        public NRF52840_CCM(IMachine machine) : base(machine)
        {
            IRQ = new GPIO();
            DefineRegisters();
        }

        public override void Reset()
        {
            base.Reset();
            nonce = new byte[13];
            key = new byte[16];
            UpdateInterrupts();
        }

        public long Size => 0x1000;

        public GPIO IRQ { get; }

        public event Action<uint> EventTriggered;

        // How many packets it has encrypted and decrypted, and how many of those had a MIC that was wrong: for a test.
        public int Encrypted { get; private set; }
        public int Decrypted { get; private set; }
        public int MicFailures { get; private set; }

        private void DefineRegisters()
        {
            Registers.TasksKsgen.Define(this)
                .WithFlag(0, FieldMode.Write, name: "TASKS_KSGEN", writeCallback: (_, value) => { if(value) KeyStreamGenerate(); })
                .WithReservedBits(1, 31);
            Registers.TasksCrypt.Define(this)
                .WithFlag(0, FieldMode.Write, name: "TASKS_CRYPT", writeCallback: (_, value) => { if(value) Crypt(); })
                .WithReservedBits(1, 31);
            Registers.TasksStop.Define(this)
                .WithFlag(0, FieldMode.Write, name: "TASKS_STOP")
                .WithReservedBits(1, 31);
            Registers.TasksRateOverride.Define(this)
                .WithFlag(0, FieldMode.Write, name: "TASKS_RATEOVERRIDE")
                .WithReservedBits(1, 31);

            Registers.EventsEndKsgen.Define(this)
                .WithFlag(0, out endKsgen, name: "EVENTS_ENDKSGEN")
                .WithReservedBits(1, 31)
                .WithWriteCallback((_, __) => UpdateInterrupts());
            Registers.EventsEndCrypt.Define(this)
                .WithFlag(0, out endCrypt, name: "EVENTS_ENDCRYPT")
                .WithReservedBits(1, 31)
                .WithWriteCallback((_, __) => UpdateInterrupts());
            Registers.EventsError.Define(this)
                .WithFlag(0, out error, name: "EVENTS_ERROR")
                .WithReservedBits(1, 31)
                .WithWriteCallback((_, __) => UpdateInterrupts());

            Registers.Shorts.Define(this)
                .WithFlag(0, out shortEndKsgenCrypt, name: "ENDKSGEN_CRYPT")
                .WithReservedBits(1, 31);
            Registers.IntEnSet.Define(this)
                .WithFlags(0, 3, out interruptEnabled, FieldMode.Read | FieldMode.Set, name: "INTENSET")
                .WithReservedBits(3, 29)
                .WithWriteCallback((_, __) => UpdateInterrupts());
            Registers.IntEnClr.Define(this)
                .WithFlags(0, 3, name: "INTENCLR",
                    writeCallback: (i, _, value) => { if(value) interruptEnabled[i].Value = false; },
                    valueProviderCallback: (i, _) => interruptEnabled[i].Value)
                .WithReservedBits(3, 29)
                .WithWriteCallback((_, __) => UpdateInterrupts());

            Registers.MicStatus.Define(this)
                .WithFlag(0, out micStatus, FieldMode.Read, name: "MICSTATUS")
                .WithReservedBits(1, 31);
            Registers.Enable.Define(this)
                .WithValueField(0, 2, out enable, name: "ENABLE")
                .WithReservedBits(2, 30);
            // MODE for the CCM, NIRK for the AAR.
            Registers.Mode.Define(this)
                .WithValueField(0, 32, out mode, name: "MODE/NIRK");
            // CNFPTR for the CCM, IRKPTR for the AAR.
            Registers.ConfigPointer.Define(this)
                .WithValueField(0, 32, out configPointer, name: "CNFPTR/IRKPTR");
            Registers.InPointer.Define(this)
                .WithValueField(0, 32, out inPointer, name: "INPTR");
            // OUTPTR for the CCM, ADDRPTR for the AAR.
            Registers.OutPointer.Define(this)
                .WithValueField(0, 32, out outPointer, name: "OUTPTR/ADDRPTR");
            Registers.ScratchPointer.Define(this)
                .WithValueField(0, 32, name: "SCRATCHPTR");
            Registers.MaxPacketSize.Define(this)
                .WithValueField(0, 8, name: "MAXPACKETSIZE")
                .WithReservedBits(8, 24);
            Registers.RateOverride.Define(this)
                .WithValueField(0, 2, name: "RATEOVERRIDE")
                .WithReservedBits(2, 30);
        }

        private bool IsAar => enable.Value == AarEnabled;

        private void Raise(IFlagRegisterField field, Registers register)
        {
            field.Value = true;
            EventTriggered?.Invoke((uint)register);
            UpdateInterrupts();
        }

        // TASKS_KSGEN, which is the AAR's TASKS_START.
        private void KeyStreamGenerate()
        {
            if(IsAar)
            {
                // EVENTS_END and EVENTS_NOTRESOLVED, at 0x100 and 0x108, which are the CCM's ENDKSGEN and ERROR.
                Raise(endKsgen, Registers.EventsEndKsgen);
                Raise(error, Registers.EventsError);
                return;
            }
            if(enable.Value != CcmEnabled)
            {
                this.Log(LogLevel.Warning, "KSGEN while the CCM isn't enabled");
                return;
            }
            var cnf = sysbus.ReadBytes(configPointer.Value, ConfigSize);
            key = new byte[16];
            Array.Copy(cnf, 0, key, 0, 16);
            nonce = new byte[13];
            Array.Copy(cnf, 16, nonce, 0, 5);
            nonce[4] = (byte)((nonce[4] & 0x7f) | ((cnf[24] & 1) << 7));
            Array.Copy(cnf, 25, nonce, 5, 8);
            Raise(endKsgen, Registers.EventsEndKsgen);
            if(shortEndKsgenCrypt.Value)
            {
                Crypt();
            }
        }

        private void Crypt()
        {
            if(enable.Value != CcmEnabled)
            {
                return;
            }
            var decrypt = (mode.Value & 1) != 0;
            var header = sysbus.ReadBytes(inPointer.Value, 3);
            int length = header[1];
            if(length == 0)
            {
                // An empty PDU isn't encrypted, and has no MIC.
                sysbus.WriteBytes(header, outPointer.Value);
                micStatus.Value = true;
                Raise(endCrypt, Registers.EventsEndCrypt);
                return;
            }
            if(decrypt && length < MicSize + 1)
            {
                micStatus.Value = false;
                Raise(error, Registers.EventsError);
                Raise(endCrypt, Registers.EventsEndCrypt);
                return;
            }
            var payload = sysbus.ReadBytes(inPointer.Value + 3, length);
            // The additional data is the header's first byte with NESN, SN and MD masked out: Vol 6 Part E 2.2.
            var aad = new byte[] { (byte)(header[0] & 0xe3) };
            byte[] output;
            if(decrypt)
            {
                var plain = new byte[length - MicSize];
                var mic = new byte[MicSize];
                Array.Copy(payload, plain.Length, mic, 0, MicSize);
                var ciphertext = new byte[plain.Length];
                Array.Copy(payload, ciphertext, plain.Length);
                var ok = Ccm(ciphertext, aad, false, out var tag);
                plain = ok;
                var good = true;
                for(var i = 0; i < MicSize; i++)
                {
                    good &= tag[i] == mic[i];
                }
                micStatus.Value = good;
                Decrypted++;
                if(!good)
                {
                    MicFailures++;
                }
                output = new byte[3 + plain.Length];
                output[0] = header[0];
                output[1] = (byte)plain.Length;
                output[2] = header[2];
                Array.Copy(plain, 0, output, 3, plain.Length);
            }
            else
            {
                var sealedPayload = Ccm(payload, aad, true, out var tag);
                Encrypted++;
                output = new byte[3 + length + MicSize];
                output[0] = header[0];
                output[1] = (byte)(length + MicSize);
                output[2] = header[2];
                Array.Copy(sealedPayload, 0, output, 3, length);
                Array.Copy(tag, 0, output, 3 + length, MicSize);
            }
            sysbus.WriteBytes(output, outPointer.Value);
            Raise(endCrypt, Registers.EventsEndCrypt);
        }

        // AES-CCM, RFC 3610, with Bluetooth's parameters: a 13-byte nonce, so a 2-byte length, and a 4-byte MIC.
        // Returns the data encrypted or decrypted, and the MIC of the plaintext.
        private byte[] Ccm(byte[] data, byte[] aad, bool encrypting, out byte[] tag)
        {
            using(var aes = Aes.Create())
            {
                aes.Key = key;
                Func<byte[], byte[]> e = block => aes.EncryptEcb(block, PaddingMode.None);
                var result = new byte[data.Length];
                // The counter blocks: flags 1 (L - 1), the nonce, the counter.
                for(var i = 0; i * 16 < data.Length; i++)
                {
                    var a = CounterBlock(i + 1);
                    var s = e(a);
                    for(var j = 0; j < 16 && i * 16 + j < data.Length; j++)
                    {
                        result[i * 16 + j] = (byte)(data[i * 16 + j] ^ s[j]);
                    }
                }
                var plain = encrypting ? data : result;
                // The CBC-MAC: B0 with flags of Adata, M' = (4 - 2) / 2 and L' = 1, then the additional data with its
                // length, then the message, each padded to a block.
                var b0 = new byte[16];
                b0[0] = (byte)(0x40 | (((MicSize - 2) / 2) << 3) | 1);
                Array.Copy(nonce, 0, b0, 1, 13);
                b0[14] = (byte)(plain.Length >> 8);
                b0[15] = (byte)plain.Length;
                var x = e(b0);
                var adata = new byte[16];
                adata[0] = 0;
                adata[1] = (byte)aad.Length;
                Array.Copy(aad, 0, adata, 2, aad.Length);
                x = e(Xor(x, adata, 0));
                for(var i = 0; i < plain.Length; i += 16)
                {
                    x = e(Xor(x, plain, i));
                }
                var s0 = e(CounterBlock(0));
                tag = new byte[MicSize];
                for(var j = 0; j < MicSize; j++)
                {
                    tag[j] = (byte)(x[j] ^ s0[j]);
                }
                return result;
            }
        }

        private byte[] CounterBlock(int i)
        {
            var a = new byte[16];
            a[0] = 1;
            Array.Copy(nonce, 0, a, 1, 13);
            a[14] = (byte)(i >> 8);
            a[15] = (byte)i;
            return a;
        }

        private static byte[] Xor(byte[] x, byte[] data, int offset)
        {
            var o = (byte[])x.Clone();
            for(var j = 0; j < 16 && offset + j < data.Length; j++)
            {
                o[j] ^= data[offset + j];
            }
            return o;
        }

        private void UpdateInterrupts()
        {
            var flag = (endKsgen.Value && interruptEnabled[0].Value)
                || (endCrypt.Value && interruptEnabled[1].Value)
                || (error.Value && interruptEnabled[2].Value);
            IRQ.Set(flag);
        }

        private IFlagRegisterField endKsgen;
        private IFlagRegisterField endCrypt;
        private IFlagRegisterField error;
        private IFlagRegisterField shortEndKsgenCrypt;
        private IFlagRegisterField[] interruptEnabled;
        private IFlagRegisterField micStatus;
        private IValueRegisterField enable;
        private IValueRegisterField mode;
        private IValueRegisterField configPointer;
        private IValueRegisterField inPointer;
        private IValueRegisterField outPointer;

        private byte[] key = new byte[16];
        private byte[] nonce = new byte[13];

        private const int ConfigSize = 33;
        private const int MicSize = 4;
        private const ulong CcmEnabled = 2;
        private const ulong AarEnabled = 3;

        private enum Registers
        {
            TasksKsgen = 0x000,
            TasksCrypt = 0x004,
            TasksStop = 0x008,
            TasksRateOverride = 0x00C,
            EventsEndKsgen = 0x100,
            EventsEndCrypt = 0x104,
            EventsError = 0x108,
            Shorts = 0x200,
            IntEnSet = 0x304,
            IntEnClr = 0x308,
            MicStatus = 0x400,
            Enable = 0x500,
            Mode = 0x504,
            ConfigPointer = 0x508,
            InPointer = 0x50C,
            OutPointer = 0x510,
            ScratchPointer = 0x514,
            MaxPacketSize = 0x518,
            RateOverride = 0x51C,
        }
    }
}
