//! NETLINK_ROUTE sockets: what glibc's `getifaddrs`, `if_nameindex`, browsers and `ip`
//! ask the kernel about network interfaces. Two interfaces exist: `lo` (127.0.0.1/8) and
//! `eth0` with the machine's address. Requests to change anything are refused.

use super::*;

pub(crate) struct NlSock {
    pub(crate) nonblock: bool,
    /// Replies waiting to be read, one datagram each.
    q: alloc::collections::VecDeque<Vec<u8>>,
    port: u32,
}

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const RTM_NEWLINK: u16 = 16;
const RTM_GETLINK: u16 = 18;
const RTM_NEWADDR: u16 = 20;
const RTM_GETADDR: u16 = 22;
const RTM_NEWROUTE: u16 = 24;
const RTM_GETROUTE: u16 = 26;
const NLM_F_MULTI: u16 = 2;
const NLM_F_ACK: u16 = 4;
const NLM_F_DUMP: u16 = 0x300;

pub(crate) fn new(nonblock: bool) -> NlSock {
    NlSock { nonblock, q: alloc::collections::VecDeque::new(), port: proc().pid as u32 }
}

fn align4(v: &mut Vec<u8>) {
    while v.len() % 4 != 0 {
        v.push(0);
    }
}

fn attr(v: &mut Vec<u8>, ty: u16, data: &[u8]) {
    v.extend_from_slice(&((4 + data.len()) as u16).to_le_bytes());
    v.extend_from_slice(&ty.to_le_bytes());
    v.extend_from_slice(data);
    align4(v);
}

fn msg(ty: u16, flags: u16, seq: u32, port: u32, body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(16 + body.len());
    v.extend_from_slice(&((16 + body.len()) as u32).to_le_bytes());
    v.extend_from_slice(&ty.to_le_bytes());
    v.extend_from_slice(&flags.to_le_bytes());
    v.extend_from_slice(&seq.to_le_bytes());
    v.extend_from_slice(&port.to_le_bytes());
    v.extend_from_slice(body);
    align4(&mut v);
    v
}

/// (index, name, flags, mac, mtu)
fn links() -> [(i32, &'static str, u32, [u8; 6], u32); 2] {
    // IFF_UP | IFF_RUNNING | IFF_LOOPBACK / IFF_BROADCAST | IFF_MULTICAST | IFF_LOWER_UP
    [(1, "lo", 0x1 | 0x40 | 0x8 | 0x10000, [0; 6], 65536), (2, "eth0", 0x1 | 0x40 | 0x2 | 0x1000 | 0x10000, [0x02, 0x00, 0x0b, 0x17, 0x00, 0x01], 1500)]
}

/// The older way to ask the same: `SIOCGIF…` on any socket (Wine, busybox, Java…).
pub(crate) fn ioctl(req: u64, arg: u64) -> i64 {
    let ip = orbyt_kernel::net::proto::guest_ip();
    let mask = orbyt_kernel::net::proto::subnet_mask();
    let inet = |a: [u8; 4]| {
        let mut v = [0u8; 24];
        v[0] = 2; // AF_INET
        v[4..8].copy_from_slice(&a);
        v
    };
    let address = |idx: i32| if idx == 1 { Some([127, 0, 0, 1]) } else { Some(ip).filter(|a| *a != [0; 4]) };
    if req == 0x8912 {
        // SIOCGIFCONF: every interface that has an address; without a buffer, the room needed.
        let Some(c) = uslice(arg, 16) else { return -EFAULT };
        let room = i32::from_le_bytes(c[..4].try_into().unwrap()).max(0) as usize;
        let buf = u64::from_le_bytes(c[8..].try_into().unwrap());
        let mut out = Vec::new();
        for (idx, name, ..) in links() {
            let Some(a) = address(idx) else { continue };
            let mut r = [0u8; 40];
            r[..name.len()].copy_from_slice(name.as_bytes());
            r[16..].copy_from_slice(&inet(a));
            out.extend_from_slice(&r);
        }
        if buf != 0 {
            out.truncate(room / 40 * 40);
            if !out.is_empty() && !put(buf, &out) {
                return -EFAULT;
            }
        }
        return if put(arg, &(out.len() as i32).to_le_bytes()) { 0 } else { -EFAULT };
    }
    let Some(r) = uslice(arg, 40) else { return -EFAULT };
    let name = &r[..r[..16].iter().position(|&b| b == 0).unwrap_or(16)];
    let number = i32::from_le_bytes(r[16..20].try_into().unwrap());
    let Some((idx, name, flags, mac, mtu)) = links().into_iter().find(|l| if req == 0x8910 { l.0 == number } else { l.1.as_bytes() == name }) else {
        return -ENODEV;
    };
    let mut v = [0u8; 24];
    match req {
        0x8910 => {
            // SIOCGIFNAME
            let mut n = [0u8; 16];
            n[..name.len()].copy_from_slice(name.as_bytes());
            return if put(arg, &n) { 0 } else { -EFAULT };
        }
        0x8913 => v[..2].copy_from_slice(&(flags as u16).to_le_bytes()), // SIOCGIFFLAGS
        0x8915 | 0x8919 | 0x891B => {
            // Address, broadcast address and mask
            let Some(a) = address(idx) else { return -99 }; // EADDRNOTAVAIL
            let m = if idx == 1 { [255, 0, 0, 0] } else { mask };
            v = inet(match req {
                0x8915 => a,
                0x891B => m,
                _ if idx == 1 => [0; 4],
                _ => (u32::from_be_bytes(a) | !u32::from_be_bytes(m)).to_be_bytes(),
            });
        }
        0x891D => {}                                                   // SIOCGIFMETRIC
        0x8921 => v[..4].copy_from_slice(&mtu.to_le_bytes()),          // SIOCGIFMTU
        0x8927 => {
            // SIOCGIFHWADDR
            v[..2].copy_from_slice(&(if idx == 1 { 772u16 } else { 1 }).to_le_bytes());
            v[2..8].copy_from_slice(&mac);
        }
        0x8933 => v[..4].copy_from_slice(&idx.to_le_bytes()),          // SIOCGIFINDEX
        0x8942 => v[..4].copy_from_slice(&1000i32.to_le_bytes()),      // SIOCGIFTXQLEN
        _ => return -ENOTTY,
    }
    if put(arg + 16, &v) {
        0
    } else {
        -EFAULT
    }
}

/// The same once more, as files: `/sys/class/net/…` and `/proc/net/…`.
pub(crate) fn file(lp: &str) -> Option<String> {
    let hex = |a: [u8; 4]| format!("{:08X}", u32::from_le_bytes(a));
    if let Some(rest) = lp.strip_prefix("/sys/class/net/") {
        let (name, what) = rest.split_once('/')?;
        let (idx, _, flags, mac, mtu) = links().into_iter().find(|l| l.1 == name)?;
        return Some(match what {
            "carrier" => String::from("1\n"),
            "operstate" => String::from(if idx == 1 { "unknown\n" } else { "up\n" }),
            "address" => format!("{}\n", mac.map(|b| format!("{:02x}", b)).join(":")),
            "mtu" => format!("{}\n", mtu),
            "ifindex" => format!("{}\n", idx),
            "flags" => format!("0x{:x}\n", flags & 0xFFFF),
            "type" => String::from(if idx == 1 { "772\n" } else { "1\n" }),
            _ => return None,
        });
    }
    match lp {
        "/proc/net/dev" => {
            let mut s = String::from(
                "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n",
            );
            for (_, name, ..) in links() {
                s.push_str(&format!("{:>6}: 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n", name));
            }
            Some(s)
        }
        "/proc/net/route" => {
            let mut s = String::from("Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n");
            let (ip, m, gw) = (orbyt_kernel::net::proto::guest_ip(), orbyt_kernel::net::proto::subnet_mask(), orbyt_kernel::net::proto::gateway_ip());
            if gw != [0; 4] {
                s.push_str(&format!("eth0\t00000000\t{}\t0003\t0\t0\t0\t00000000\t0\t0\t0\n", hex(gw)));
            }
            if ip != [0; 4] {
                let net = core::array::from_fn(|i| ip[i] & m[i]);
                s.push_str(&format!("eth0\t{}\t00000000\t0001\t0\t0\t0\t{}\t0\t0\t0\n", hex(net), hex(m)));
            }
            Some(s)
        }
        _ => None,
    }
}

/// Folders of those files, and what is in them.
pub(crate) fn dir(lp: &str) -> Option<&'static [&'static str]> {
    Some(match lp {
        "/sys/class" => &["net"],
        "/sys/class/net" => &["lo", "eth0"],
        "/sys/class/net/lo" | "/sys/class/net/eth0" => &["address", "carrier", "flags", "ifindex", "mtu", "operstate", "type"],
        "/proc/net" => &["dev", "route"],
        _ => return None,
    })
}

fn link_body(idx: i32, name: &str, flags: u32, mac: [u8; 6], mtu: u32) -> Vec<u8> {
    // ifinfomsg: family, pad, type, index, flags, change
    let mut b = Vec::new();
    b.push(0);
    b.push(0);
    b.extend_from_slice(&(if idx == 1 { 772u16 } else { 1u16 }).to_le_bytes()); // ARPHRD_LOOPBACK / ETHER
    b.extend_from_slice(&idx.to_le_bytes());
    b.extend_from_slice(&flags.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    let mut nm = name.as_bytes().to_vec();
    nm.push(0);
    attr(&mut b, 3, &nm); // IFLA_IFNAME
    attr(&mut b, 4, &mtu.to_le_bytes()); // IFLA_MTU
    attr(&mut b, 1, &mac); // IFLA_ADDRESS
    attr(&mut b, 2, &if idx == 1 { [0u8; 6] } else { [0xff; 6] }); // IFLA_BROADCAST
    attr(&mut b, 16, &[6]); // IFLA_OPERSTATE: up
    attr(&mut b, 13, &1000u32.to_le_bytes()); // IFLA_TXQLEN
    b
}

fn prefix_len(mask: [u8; 4]) -> u8 {
    u32::from_be_bytes(mask).count_ones() as u8
}

fn addr_body(idx: i32, ip: [u8; 4], plen: u8, label: &str) -> Vec<u8> {
    // ifaddrmsg: family, prefixlen, flags, scope, index
    let mut b = alloc::vec![2u8, plen, 0x80, if idx == 1 { 254 } else { 0 }];
    b.extend_from_slice(&(idx as u32).to_le_bytes());
    attr(&mut b, 1, &ip); // IFA_ADDRESS
    attr(&mut b, 2, &ip); // IFA_LOCAL
    if idx != 1 {
        let m = u32::from_be_bytes(orbyt_kernel::net::proto::subnet_mask());
        let bc = (u32::from_be_bytes(ip) | !m).to_be_bytes();
        attr(&mut b, 4, &bc); // IFA_BROADCAST
    }
    let mut l = label.as_bytes().to_vec();
    l.push(0);
    attr(&mut b, 3, &l); // IFA_LABEL
    b
}

fn route_body(gw: [u8; 4]) -> Vec<u8> {
    // rtmsg: family, dst_len, src_len, tos, table, protocol, scope, type, flags
    let mut b = alloc::vec![2u8, 0, 0, 0, 254, 3, 0, 1];
    b.extend_from_slice(&0u32.to_le_bytes());
    attr(&mut b, 15, &254u32.to_le_bytes()); // RTA_TABLE
    attr(&mut b, 5, &gw); // RTA_GATEWAY
    attr(&mut b, 4, &2u32.to_le_bytes()); // RTA_OIF
    b
}

fn error(seq: u32, port: u32, code: i32, req: &[u8]) -> Vec<u8> {
    let mut b = code.to_le_bytes().to_vec();
    b.extend_from_slice(&req[..req.len().min(16)]);
    msg(NLMSG_ERROR, 0, seq, port, &b)
}

/// Handles the requests in one datagram; returns the bytes taken.
pub(crate) fn send(s: &mut NlSock, data: &[u8]) -> i64 {
    let mut i = 0;
    while i + 16 <= data.len() {
        let len = u32::from_le_bytes(data[i..i + 4].try_into().unwrap()) as usize;
        if len < 16 || i + len > data.len() {
            break;
        }
        let ty = u16::from_le_bytes([data[i + 4], data[i + 5]]);
        let flags = u16::from_le_bytes([data[i + 6], data[i + 7]]);
        let seq = u32::from_le_bytes(data[i + 8..i + 12].try_into().unwrap());
        let req = &data[i..i + len];
        let port = s.port;
        let dump = flags & NLM_F_DUMP != 0;
        let mut parts: Vec<Vec<u8>> = Vec::new();
        match ty {
            RTM_GETLINK => {
                for (idx, name, fl, mac, mtu) in links() {
                    parts.push(msg(RTM_NEWLINK, if dump { NLM_F_MULTI } else { 0 }, seq, port, &link_body(idx, name, fl, mac, mtu)));
                }
            }
            RTM_GETADDR => {
                let fam = data.get(i + 16).copied().unwrap_or(0);
                if fam == 0 || fam == 2 {
                    let ip = orbyt_kernel::net::proto::guest_ip();
                    parts.push(msg(RTM_NEWADDR, NLM_F_MULTI, seq, port, &addr_body(1, [127, 0, 0, 1], 8, "lo")));
                    if ip != [0; 4] {
                        let plen = prefix_len(orbyt_kernel::net::proto::subnet_mask());
                        parts.push(msg(RTM_NEWADDR, NLM_F_MULTI, seq, port, &addr_body(2, ip, plen, "eth0")));
                    }
                }
            }
            RTM_GETROUTE => {
                let gw = orbyt_kernel::net::proto::gateway_ip();
                if gw != [0; 4] {
                    parts.push(msg(RTM_NEWROUTE, NLM_F_MULTI, seq, port, &route_body(gw)));
                }
            }
            NLMSG_DONE | 1 => {} // NOOP
            _ => {
                // Changes (new address, link up…) and other families: not allowed.
                s.q.push_back(error(seq, port, -(EPERM as i32), req));
                i += (len + 3) & !3;
                continue;
            }
        }
        let mut dgram: Vec<u8> = parts.concat();
        if dump {
            dgram.extend(msg(NLMSG_DONE, NLM_F_MULTI, seq, port, &0i32.to_le_bytes()));
        } else if dgram.is_empty() || flags & NLM_F_ACK != 0 {
            dgram.extend(error(seq, port, 0, req));
        }
        s.q.push_back(dgram);
        i += (len + 3) & !3;
    }
    push_wake(KEY_POLL);
    data.len() as i64
}

/// Next reply datagram: (bytes, truncated).
pub(crate) fn recv(s: &mut NlSock, max: usize, peek: bool, dontwait: bool) -> Result<(Vec<u8>, bool), i64> {
    let Some(front) = s.q.front() else {
        if s.nonblock || dontwait {
            return Err(-EAGAIN);
        }
        return Err(would_block(KEY_POLL, None));
    };
    let truncated = front.len() > max;
    let mut d = if peek { front.clone() } else { s.q.pop_front().unwrap() };
    d.truncate(max);
    Ok((d, truncated))
}

pub(crate) fn ready(s: &NlSock) -> u32 {
    (!s.q.is_empty() as u32) | 4
}

/// sockaddr_nl of this socket (or of the kernel, as a peer).
pub(crate) fn addr(s: &NlSock, peer: bool) -> Vec<u8> {
    let mut b = alloc::vec![0u8; 12];
    b[..2].copy_from_slice(&16u16.to_le_bytes());
    if !peer {
        b[4..8].copy_from_slice(&s.port.to_le_bytes());
    }
    b
}
