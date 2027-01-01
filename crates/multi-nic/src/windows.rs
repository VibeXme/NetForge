use std::ffi::c_void;
use std::io;
use std::mem::{size_of, zeroed};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::windows::io::AsRawSocket;
use std::ptr::{null, null_mut};
use std::time::Duration;

use socket2::Socket;
use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, INVALID_HANDLE_VALUE};
use windows_sys::Win32::NetworkManagement::IpHelper::*;
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::*;

use crate::{Adapter, AdapterSource, Kind};

pub struct System;

/// Safety: `s` is null or a zero-terminated string.
unsafe fn wide(s: *const u16) -> String {
    if s.is_null() {
        return String::new();
    }
    unsafe {
        let len = (0..).take_while(|&i| *s.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(s, len))
    }
}

/// Safety: `a` holds a valid sockaddr pointer, or null.
unsafe fn ip(a: &SOCKET_ADDRESS) -> Option<IpAddr> {
    if a.lpSockaddr.is_null() {
        return None;
    }
    unsafe {
        match (*a.lpSockaddr).sa_family {
            AF_INET => Some(Ipv4Addr::from((*(a.lpSockaddr as *const SOCKADDR_IN)).sin_addr.S_un.S_addr.to_ne_bytes()).into()),
            AF_INET6 => Some(Ipv6Addr::from((*(a.lpSockaddr as *const SOCKADDR_IN6)).sin6_addr.u.Byte).into()),
            _ => None,
        }
    }
}

/// Safety: `a` came from GetAdaptersAddresses and its buffer is still alive.
unsafe fn read(a: &IP_ADAPTER_ADDRESSES_LH) -> Adapter {
    unsafe {
        let (mut ipv4, mut ipv6, mut gateway) = (vec![], vec![], None);
        let mut u = a.FirstUnicastAddress;
        while let Some(at) = u.as_ref() {
            // Preferred only: a duplicate or expired address can't be bound.
            if at.DadState == IpDadStatePreferred {
                match ip(&at.Address) {
                    Some(IpAddr::V4(v)) if !v.is_link_local() => ipv4.push(v),
                    Some(IpAddr::V6(v)) if !v.is_unicast_link_local() => ipv6.push(v),
                    _ => {}
                }
            }
            u = at.Next;
        }
        let mut g = a.FirstGatewayAddress;
        while let Some(at) = g.as_ref() {
            let found = ip(&at.Address);
            // IPv4 first, as that is what people recognise.
            if gateway.is_none() || found.is_some_and(|f| f.is_ipv4()) {
                gateway = found.or(gateway);
            }
            g = at.Next;
        }
        let index = if a.Anonymous1.Anonymous.IfIndex != 0 { a.Anonymous1.Anonymous.IfIndex } else { a.Ipv6IfIndex };
        let mut row: MIB_IF_ROW2 = zeroed();
        row.InterfaceIndex = index;
        let known = GetIfEntry2(&mut row) == 0;
        // Bit 0 of the flags is HardwareInterface.
        let hardware = known && row.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
        let kind = match a.IfType {
            _ if !hardware => Kind::Virtual,
            IF_TYPE_ETHERNET_CSMACD => Kind::Ethernet,
            IF_TYPE_IEEE80211 => Kind::Wifi,
            _ => Kind::Other,
        };
        Adapter {
            id: std::ffi::CStr::from_ptr(a.AdapterName as *const _).to_string_lossy().into_owned(),
            name: wide(a.FriendlyName),
            index,
            kind,
            ipv4,
            ipv6,
            gateway,
            // All ones means unknown.
            link_bps: if a.ReceiveLinkSpeed == u64::MAX { 0 } else { a.ReceiveLinkSpeed },
            rx_bytes: if known { row.InOctets } else { 0 },
            tx_bytes: if known { row.OutOctets } else { 0 },
        }
    }
}

impl AdapterSource for System {
    fn list(&self) -> io::Result<Vec<Adapter>> {
        let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut size = 32 * 1024u32;
        loop {
            // u64 keeps the structures aligned.
            let mut buf = vec![0u64; size as usize / 8 + 1];
            let first = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
            match unsafe { GetAdaptersAddresses(AF_UNSPEC as u32, flags, null(), first, &mut size) } {
                0 => {}
                ERROR_BUFFER_OVERFLOW => continue,
                // ERROR_NO_DATA: no adapter at all.
                232 => return Ok(vec![]),
                e => return Err(io::Error::from_raw_os_error(e as i32)),
            }
            let mut out = vec![];
            let mut at = first as *const IP_ADAPTER_ADDRESSES_LH;
            while let Some(a) = unsafe { at.as_ref() } {
                if a.OperStatus == IfOperStatusUp && a.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
                    out.push(unsafe { read(a) });
                }
                at = a.Next;
            }
            return Ok(out);
        }
    }

    fn pin(&self, socket: &Socket, adapter: &Adapter, v6: bool) -> io::Result<()> {
        // bind() only picks the source address; this option is what picks the adapter.
        // IPv4 wants the index in network byte order, IPv6 in host order.
        let (level, option, index) =
            if v6 { (IPPROTO_IPV6, IPV6_UNICAST_IF, adapter.index) } else { (IPPROTO_IP, IP_UNICAST_IF, adapter.index.to_be()) };
        let r = unsafe { setsockopt(socket.as_raw_socket() as SOCKET, level, option, &index as *const u32 as *const u8, size_of::<u32>() as i32) };
        if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    fn ping(&self, adapter: &Adapter, to: Ipv4Addr, timeout: Duration) -> Option<Duration> {
        let from = u32::from_ne_bytes(adapter.ipv4.first()?.octets());
        let data = [0u8; 8];
        // Room for the reply, the data, and the 8 bytes an ICMP error may add.
        let mut reply = [0u64; (size_of::<ICMP_ECHO_REPLY>() + 8 + 8 + 16) / 8 + 1];
        unsafe {
            let h = IcmpCreateFile();
            if h == INVALID_HANDLE_VALUE {
                return None;
            }
            let n = IcmpSendEcho2Ex(
                h,
                null_mut(),
                None,
                null(),
                from,
                u32::from_ne_bytes(to.octets()),
                data.as_ptr() as *const c_void,
                data.len() as u16,
                null(),
                reply.as_mut_ptr() as *mut c_void,
                size_of_val(&reply) as u32,
                timeout.as_millis() as u32,
            );
            IcmpCloseHandle(h);
            let r = &*(reply.as_ptr() as *const ICMP_ECHO_REPLY);
            (n > 0 && r.Status == 0).then(|| Duration::from_millis(r.RoundTripTime as u64))
        }
    }
}
