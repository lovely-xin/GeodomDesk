use std::fmt::Formatter;
use zerocopy::{AsBytes, FromBytes, FromZeroes, LittleEndian, U32};

pub type BytesMut = bytes::BytesMut;
pub type Bytes = bytes::Bytes;

bitflags::bitflags! {
    #[derive(Debug)]
    struct KcpPacketHeaderFlags: u8 {
        const SYN = 0b0000_0001;
        const ACK = 0b0000_0010;
        const FIN = 0b0000_0100;
        const DATA = 0b0000_1000;
        const RST = 0b0001_0000;

        const PING = 0b0010_0000;
        const PONG = 0b0100_0000;

        const _ = !0;
    }
}

#[repr(C, packed)]
#[derive(AsBytes, FromBytes, FromZeroes, Clone, Default)]
pub struct KcpPacketHeader {
    conv: U32<LittleEndian>,
    src_session_id: U32<LittleEndian>,
    dst_session_id: U32<LittleEndian>,
    flag: u8,
    rsv: u8,
}

impl KcpPacketHeader {
    pub fn conv(&self) -> u32 {
        self.conv.into()
    }

    pub fn src_session_id(&self) -> u32 {
        self.src_session_id.into()
    }

    pub fn dst_session_id(&self) -> u32 {
        self.dst_session_id.into()
    }

    fn flags(&self) -> KcpPacketHeaderFlags {
        KcpPacketHeaderFlags::from_bits_retain(self.flag)
    }

    fn set_flag(&mut self, flag: KcpPacketHeaderFlags, enabled: bool) -> &mut Self {
        let mut flags = self.flags();
        flags.set(flag, enabled);
        self.flag = flags.bits();
        self
    }

    pub fn is_syn(&self) -> bool {
        self.flags().contains(KcpPacketHeaderFlags::SYN)
    }

    pub fn is_ack(&self) -> bool {
        self.flags().contains(KcpPacketHeaderFlags::ACK)
    }

    pub fn is_fin(&self) -> bool {
        self.flags().contains(KcpPacketHeaderFlags::FIN)
    }

    pub fn is_data(&self) -> bool {
        self.flags().contains(KcpPacketHeaderFlags::DATA)
    }

    pub fn is_rst(&self) -> bool {
        self.flags().contains(KcpPacketHeaderFlags::RST)
    }

    pub fn is_ping(&self) -> bool {
        self.flags().contains(KcpPacketHeaderFlags::PING)
    }

    pub fn is_pong(&self) -> bool {
        self.flags().contains(KcpPacketHeaderFlags::PONG)
    }

    pub fn set_conv(&mut self, conv: u32) -> &mut Self {
        self.conv = conv.into();
        self
    }

    pub fn set_src_session_id(&mut self, session_id: u32) -> &mut Self {
        self.src_session_id = session_id.into();
        self
    }

    pub fn set_dst_session_id(&mut self, session_id: u32) -> &mut Self {
        self.dst_session_id = session_id.into();
        self
    }

    pub fn set_syn(&mut self, syn: bool) -> &mut Self {
        self.set_flag(KcpPacketHeaderFlags::SYN, syn)
    }

    pub fn set_ack(&mut self, ack: bool) -> &mut Self {
        self.set_flag(KcpPacketHeaderFlags::ACK, ack)
    }

    pub fn set_fin(&mut self, fin: bool) -> &mut Self {
        self.set_flag(KcpPacketHeaderFlags::FIN, fin)
    }

    pub fn set_data(&mut self, data: bool) -> &mut Self {
        self.set_flag(KcpPacketHeaderFlags::DATA, data)
    }

    pub fn set_rst(&mut self, rst: bool) -> &mut Self {
        self.set_flag(KcpPacketHeaderFlags::RST, rst)
    }

    pub fn set_ping(&mut self, ping: bool) -> &mut Self {
        self.set_flag(KcpPacketHeaderFlags::PING, ping)
    }

    pub fn set_pong(&mut self, pong: bool) -> &mut Self {
        self.set_flag(KcpPacketHeaderFlags::PONG, pong)
    }
}

impl std::fmt::Debug for KcpPacketHeader {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KcpPacketHeader")
            .field("conv", &self.conv())
            .field("src_session_id", &self.src_session_id())
            .field("dst_session_id", &self.dst_session_id())
            .field("flag", &self.flags())
            .finish()
    }
}

#[derive(Clone)]
pub struct KcpPacket {
    inner: BytesMut,
}

impl Default for KcpPacket {
    fn default() -> Self {
        Self::new(0)
    }
}

impl From<BytesMut> for KcpPacket {
    fn from(mut inner: BytesMut) -> Self {
        // Never construct a packet shorter than its header: header()/mut_header()/payload()
        // parse the fixed-size prefix and would panic on a truncated datagram.
        let header_len = std::mem::size_of::<KcpPacketHeader>();
        if inner.len() < header_len {
            inner.resize(header_len, 0);
        }
        Self { inner }
    }
}

impl std::fmt::Debug for KcpPacket {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KcpPacket")
            .field("header", &self.header())
            .field("payload_len", &self.payload().len())
            .finish()
    }
}

impl From<KcpPacket> for BytesMut {
    fn from(val: KcpPacket) -> Self {
        val.inner
    }
}

impl From<KcpPacket> for Bytes {
    fn from(val: KcpPacket) -> Self {
        val.inner.freeze()
    }
}

impl KcpPacket {
    pub fn new(body_size: usize) -> Self {
        // Control packets must not transmit spare allocator capacity.
        let len = std::mem::size_of::<KcpPacketHeader>() + body_size;
        let mut inner = BytesMut::with_capacity(len);
        inner.resize(len, 0);
        Self { inner }
    }

    pub fn new_with_payload(payload: &[u8]) -> Self {
        let mut inner =
            BytesMut::with_capacity(std::mem::size_of::<KcpPacketHeader>() + payload.len());
        inner.resize(std::mem::size_of::<KcpPacketHeader>(), 0);
        inner.extend_from_slice(payload);
        Self { inner }
    }

    pub fn mut_header(&mut self) -> &mut KcpPacketHeader {
        KcpPacketHeader::mut_from_prefix(&mut self.inner).unwrap()
    }

    pub fn header(&self) -> &KcpPacketHeader {
        KcpPacketHeader::ref_from_prefix(&self.inner).unwrap()
    }

    pub(crate) fn is_bare_reset(&self) -> bool {
        self.header().flag == KcpPacketHeaderFlags::RST.bits() && self.payload().is_empty()
    }

    pub fn payload(&self) -> &[u8] {
        &self.inner[std::mem::size_of::<KcpPacketHeader>()..]
    }

    pub fn inner(self) -> BytesMut {
        self.inner
    }

    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER_LEN: usize = std::mem::size_of::<KcpPacketHeader>();

    // Even Debug reads the header. A bad prefix would abort release builds.
    fn assert_accessors_are_safe(mut p: KcpPacket) {
        assert!(p.len() >= HEADER_LEN, "packet shorter than its header");
        let _ = p.header().conv();
        let _ = p.mut_header().set_syn(true);
        let _ = p.payload();
        let _ = format!("{p:?}");
    }

    #[test]
    fn construction_never_yields_a_packet_shorter_than_the_header() {
        assert_accessors_are_safe(KcpPacket::new(0));
        assert_accessors_are_safe(KcpPacket::default());
        assert_accessors_are_safe(KcpPacket::new_with_payload(&[]));
        for short in 0..HEADER_LEN {
            assert_accessors_are_safe(KcpPacket::from(BytesMut::from(&vec![0xABu8; short][..])));
        }
    }

    #[test]
    fn new_sizes_to_the_request() {
        for body in [0usize, 1, 7, 64, 1200] {
            let p = KcpPacket::new(body);
            assert_eq!(p.len(), HEADER_LEN + body, "body_size {body}");
            assert_eq!(p.payload().len(), body, "body_size {body}");
        }
        assert!(KcpPacket::new(0).payload().is_empty());
    }

    #[test]
    fn from_bytes_preserves_payload_and_pads_only_short_input() {
        let payload = b"payload";
        let mut bytes = BytesMut::from(&[0u8; HEADER_LEN][..]);
        bytes.extend_from_slice(payload);
        let p = KcpPacket::from(bytes);
        let debug = format!("{p:?}");
        assert!(debug.contains("payload_len: 7"));
        assert!(!debug.contains(&format!("{payload:?}")));
        assert_eq!(
            p.payload(),
            payload,
            "a full-length buffer must pass through"
        );

        // Short input is padded to exactly the header, never further.
        let p = KcpPacket::from(BytesMut::from(&[0xABu8; 3][..]));
        assert_eq!(p.len(), HEADER_LEN);
        assert!(p.payload().is_empty());
    }

    #[test]
    fn flags_round_trip_without_changing_other_bits() {
        let mut with_data = KcpPacket::new(1);
        with_data.mut_header().set_rst(true);
        assert!(!with_data.is_bare_reset());

        let flag_offset = HEADER_LEN - 2;
        for flag in 0u8..=255 {
            let mut bytes = BytesMut::from(&[0u8; HEADER_LEN][..]);
            bytes[flag_offset] = flag;
            let mut p = KcpPacket::from(bytes);
            assert_eq!(p.is_bare_reset(), flag == 16);
            let h = p.mut_header();
            assert_eq!(h.is_syn(), flag & 0b1 != 0);
            assert_eq!(h.is_ack(), flag & 2 != 0);
            assert_eq!(h.is_fin(), flag & 4 != 0);
            assert_eq!(h.is_data(), flag & 8 != 0);
            assert_eq!(h.is_rst(), flag & 16 != 0);
            assert_eq!(h.is_ping(), flag & 32 != 0);
            assert_eq!(h.is_pong(), flag & 64 != 0);

            // Toggling one bit must preserve every other flag, including reserved bits.
            h.set_ack(true);
            assert_eq!(h.flag, flag | 2);
            h.set_ack(false);
            assert_eq!(h.flag, flag & !2);
        }
    }
}
