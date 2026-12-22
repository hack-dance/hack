use super::{
    ContainerBindMount, ContainerStopSignal, ContainerSummary, DaemonKind, DaemonLifecycle, Error,
    Handle, Signal, Stream,
};

pub fn take<'a>(r: &mut &'a [u8], n: usize) -> Result<&'a [u8], Error> {
    let (value, rest) = r.split_at_checked(n).ok_or(Error::Invalid)?;
    *r = rest;
    Ok(value)
}
pub fn put(w: &mut Vec<u8>, data: &[u8]) -> Result<(), Error> {
    if data.len() > super::MAX_FRAME - w.len() {
        return Err(Error::Size);
    }
    w.extend_from_slice(data);
    Ok(())
}

pub trait Field {
    type Value;
    fn read(r: &mut &[u8]) -> Result<Self::Value, Error>;
    fn write(w: &mut Vec<u8>, value: &Self::Value) -> Result<(), Error>;
}
macro_rules! integer {
    ($codec:ident,$ty:ty) => {
        pub struct $codec;
        impl Field for $codec {
            type Value = $ty;
            fn read(r: &mut &[u8]) -> Result<$ty, Error> {
                Ok(<$ty>::from_be_bytes(
                    take(r, size_of::<$ty>())?
                        .try_into()
                        .map_err(|_| Error::Invalid)?,
                ))
            }
            fn write(w: &mut Vec<u8>, v: &$ty) -> Result<(), Error> {
                put(w, &v.to_be_bytes())
            }
        }
    };
}
integer!(U8, u8);
integer!(U16, u16);
integer!(I32, i32);
integer!(U32, u32);
integer!(U64, u64);

fn len(r: &mut &[u8], limit: usize) -> Result<usize, Error> {
    let n = U16::read(r)? as usize;
    if n > limit {
        return Err(Error::Size);
    }
    Ok(n)
}
fn write_len(w: &mut Vec<u8>, n: usize, limit: usize) -> Result<(), Error> {
    if n > limit {
        return Err(Error::Size);
    }
    U16::write(w, &(n as u16))
}
fn bytes<'a>(r: &mut &'a [u8], limit: usize) -> Result<&'a [u8], Error> {
    let n = len(r, limit)?;
    take(r, n)
}
fn write_bytes(w: &mut Vec<u8>, v: &[u8], limit: usize) -> Result<(), Error> {
    write_len(w, v.len(), limit)?;
    put(w, v)
}

pub struct ByteString<const LIMIT: usize>;
impl<const LIMIT: usize> Field for ByteString<LIMIT> {
    type Value = Vec<u8>;
    fn read(r: &mut &[u8]) -> Result<Self::Value, Error> {
        Ok(bytes(r, LIMIT)?.to_vec())
    }
    fn write(w: &mut Vec<u8>, v: &Self::Value) -> Result<(), Error> {
        write_bytes(w, v, LIMIT)
    }
}

pub type Bytes = ByteString<32768>;
// Start can use the rest of the enclosing frame. Retain the u16 wire length.
pub type StartStdin = ByteString<{ u16::MAX as usize }>;

pub struct Text<const N: usize>;
impl<const N: usize> Field for Text<N> {
    type Value = String;
    fn read(r: &mut &[u8]) -> Result<String, Error> {
        let v = std::str::from_utf8(bytes(r, N)?).map_err(|_| Error::Invalid)?;
        if v.contains('\0') {
            return Err(Error::Invalid);
        }
        Ok(v.to_owned())
    }
    fn write(w: &mut Vec<u8>, v: &String) -> Result<(), Error> {
        if v.contains('\0') {
            return Err(Error::Invalid);
        }
        write_bytes(w, v.as_bytes(), N)
    }
}

macro_rules! checked {
    ($codec:ident,$base:ty,$valid:expr) => {
        pub struct $codec;
        impl Field for $codec {
            type Value = <$base as Field>::Value;
            fn read(r: &mut &[u8]) -> Result<Self::Value, Error> {
                let v = <$base>::read(r)?;
                if !($valid)(&v) {
                    return Err(Error::Invalid);
                }
                Ok(v)
            }
            fn write(w: &mut Vec<u8>, v: &Self::Value) -> Result<(), Error> {
                if !($valid)(v) {
                    return Err(Error::Invalid);
                }
                <$base>::write(w, v)
            }
        }
    };
}
fn hex(b: u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
}
fn is_valid_mount_tag(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
fn is_valid_domain(s: &str) -> bool {
    if s.is_empty() || s.len() > 253 {
        return false;
    }
    let trimmed = s.strip_suffix('.').unwrap_or(s);
    if trimmed.is_empty() {
        return false;
    }
    trimmed.split('.').all(|label| {
        let b = label.as_bytes();
        (1..=63).contains(&b.len())
            && b[0].is_ascii_alphanumeric()
            && b[b.len() - 1].is_ascii_alphanumeric()
            && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
    })
}
fn is_valid_relative_path(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('/') && !s.contains('\0') && s.split('/').all(|seg| seg != "..")
}
fn is_valid_block_device(s: &str) -> bool {
    s.len() > 5
        && s.starts_with("/dev/")
        && !s.bytes().any(|b| b.is_ascii_control())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
        && s.split('/').all(|seg| seg != "..")
}
fn is_valid_fs_type(s: &str) -> bool {
    matches!(s, "erofs" | "ext4" | "xfs" | "squashfs" | "iso9660")
}
fn is_valid_container_id(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
fn is_valid_erofs_device(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 8 && &bytes[..7] == b"/dev/vd" && bytes[7].is_ascii_lowercase()
}
fn is_valid_container_env_entry(s: &str) -> bool {
    let Some((key, _val)) = s.split_once('=') else {
        return false;
    };
    !key.is_empty() && key.len() <= 255
}
fn is_valid_container_workdir(s: &str) -> bool {
    s.starts_with('/')
        && !s.bytes().any(|b| b.is_ascii_control())
        && s.split('/').all(|seg| seg != "..")
}

checked!(Uuid, Text<36>, |s: &str| s.len() == 36
    && s.bytes().enumerate().all(|(i, b)| {
        if matches!(i, 8 | 13 | 18 | 23) {
            b == b'-'
        } else {
            hex(b)
        }
    }));
checked!(Id, Text<32>, |s: &str| s.len() == 32 && s.bytes().all(hex));
checked!(Directory, Text<4096>, |s: &str| s.starts_with('/'));
checked!(Name, Text<255>, |s: &str| !s.is_empty() && !s.contains('='));
checked!(MountTag, Text<64>, is_valid_mount_tag);
checked!(BlockDevice, Text<128>, is_valid_block_device);
checked!(FsType, Text<32>, is_valid_fs_type);
checked!(ContainerId, Text<64>, is_valid_container_id);
checked!(ErofsDevice, Text<32>, is_valid_erofs_device);
checked!(ContainerEnvEntry, Text<4096>, is_valid_container_env_entry);
checked!(ContainerWorkdir, Text<4096>, is_valid_container_workdir);
checked!(ContainerExecWorkdir, Text<4096>, |s: &str| {
    s.is_empty() || is_valid_container_workdir(s)
});
checked!(BinfmtPath, Directory, |s: &str| !s.contains(':')
    && !s.bytes().any(|b| b.is_ascii_control())
    && s.split('/').all(|seg| seg != ".."));
checked!(OwnerToken, Text<128>, |s: &str| !s.is_empty()
    && !s.bytes().any(|b| b.is_ascii_control()));
checked!(IpAddress, Text<45>, |s: &str| s
    .parse::<std::net::IpAddr>()
    .is_ok());
checked!(DomainName, Text<253>, is_valid_domain);
checked!(RelativePath, Text<4096>, is_valid_relative_path);

pub struct Execution;
impl Field for Execution {
    type Value = Handle;
    fn read(r: &mut &[u8]) -> Result<Handle, Error> {
        Ok(Handle {
            boot: Uuid::read(r)?,
            incarnation: Uuid::read(r)?,
            id: Id::read(r)?,
        })
    }
    fn write(w: &mut Vec<u8>, v: &Handle) -> Result<(), Error> {
        Uuid::write(w, &v.boot)?;
        Uuid::write(w, &v.incarnation)?;
        Id::write(w, &v.id)
    }
}

pub struct List<F, const N: usize>(std::marker::PhantomData<F>);
impl<F: Field, const N: usize> Field for List<F, N> {
    type Value = Vec<F::Value>;
    fn read(r: &mut &[u8]) -> Result<Self::Value, Error> {
        (0..len(r, N)?).map(|_| F::read(r)).collect()
    }
    fn write(w: &mut Vec<u8>, v: &Self::Value) -> Result<(), Error> {
        write_len(w, v.len(), N)?;
        for item in v {
            F::write(w, item)?
        }
        Ok(())
    }
}
pub type Inventory = List<Execution, { super::MAX_JOBS as usize }>;
pub type Nameservers = List<IpAddress, 8>;
pub type SearchDomains = List<DomainName, 8>;
pub type DaemonArgs = List<Text<4096>, 128>;
pub type PathList = List<RelativePath, 128>;
pub type ContainerEnv = List<ContainerEnvEntry, 128>;
pub type ContainerOutput = Text<{ super::MAX_CONTAINER_OUTPUT_BYTES }>;
checked!(ErofsDeviceList, List<ErofsDevice, 32>, |v: &Vec<String>| !v.is_empty());
checked!(Arguments, List<Text<4096>, 128>, |v: &Vec<String>| v
    .first()
    .is_some_and(|s| !s.is_empty()));

pub struct OptU64;
impl Field for OptU64 {
    type Value = Option<u64>;
    fn read(r: &mut &[u8]) -> Result<Self::Value, Error> {
        match take(r, 1)?[0] {
            0 => Ok(None),
            1 => Ok(Some(U64::read(r)?)),
            _ => Err(Error::Invalid),
        }
    }
    fn write(w: &mut Vec<u8>, v: &Self::Value) -> Result<(), Error> {
        match v {
            None => put(w, &[0]),
            Some(n) => {
                put(w, &[1])?;
                U64::write(w, n)
            }
        }
    }
}

pub struct EnvPair;
impl Field for EnvPair {
    type Value = (String, String);
    fn read(r: &mut &[u8]) -> Result<Self::Value, Error> {
        Ok((Name::read(r)?, Text::<4096>::read(r)?))
    }
    fn write(w: &mut Vec<u8>, v: &Self::Value) -> Result<(), Error> {
        Name::write(w, &v.0)?;
        Text::<4096>::write(w, &v.1)
    }
}
checked!(Environment,List<EnvPair,128>,|v:&Vec<(String,String)>|v.iter().enumerate().all(|(i,(name,_))|v[..i].iter().all(|(other,_)|other!=name)));

macro_rules! choice {
    ($codec:ident,$value:ty; $($number:literal=>$variant:path),+) => {
        pub struct $codec;
        impl Field for $codec {
            type Value=$value;
            fn read(r:&mut &[u8])->Result<$value,Error>{match take(r,1)?[0] {$($number=>Ok($variant)),+, _=>Err(Error::Invalid)}}
            fn write(w:&mut Vec<u8>,v:&$value)->Result<(),Error>{put(w,&[match *v {$($variant=>$number),+}])}
        }
    }
}
const OFF: bool = false;
const ON: bool = true;
choice!(Flag,bool;0=>OFF,1=>ON);
choice!(SignalCode,Signal;1=>Signal::Interrupt,2=>Signal::Terminate,3=>Signal::Kill);
choice!(
    ContainerStopSignalCode,
    ContainerStopSignal;
    1 => ContainerStopSignal::Term,
    2 => ContainerStopSignal::Int,
    3 => ContainerStopSignal::Quit,
    4 => ContainerStopSignal::Hup,
    5 => ContainerStopSignal::Usr1,
    6 => ContainerStopSignal::Usr2
);
choice!(StreamCode,Stream;1=>Stream::Stdout,2=>Stream::Stderr);
choice!(DaemonKindCode,DaemonKind;1=>DaemonKind::Dockerd,2=>DaemonKind::Containerd,3=>DaemonKind::Buildkitd);
choice!(DaemonLifecycleCode,DaemonLifecycle;1=>DaemonLifecycle::Stopped,2=>DaemonLifecycle::Starting,3=>DaemonLifecycle::Running,4=>DaemonLifecycle::Quiescing);

checked!(ExitCode, I32, |n: &i32| (0..=255).contains(n));
checked!(ContainerExitCode, I32, |n: &i32| (-128..=255).contains(n));
checked!(SignalNumber, I32, |n: &i32| (1..=64).contains(n));
checked!(Jobs, U16, |n: &u16| (1..=super::MAX_JOBS).contains(n));
checked!(FrameSize, U32, |n: &u32| (super::MIN_USABLE_FRAME as u32
    ..=super::MAX_FRAME as u32)
    .contains(n));

checked!(Retention, U32, |n: &u32| (1..=65536).contains(n));
checked!(DropCaches, U8, |n: &u8| *n <= 3);
checked!(PsiPercent, U32, |n: &u32| *n <= 10_000);
checked!(Mtu, U16, |n: &u16| (576..=65535).contains(n));
checked!(VsockPort, U32, |n: &u32| *n > 0 && *n < u32::MAX);
checked!(FileMode, U32, |n: &u32| (*n & 0o600) == 0o600
    && (*n & !0o770) == 0);
checked!(ContainerTimeoutMs, U32, |n: &u32| (1..=600_000).contains(n));
checked!(MaxOutputBytes, U32, |n: &u32| *n <= super::MAX_FRAME as u32);
checked!(ContainerGraceMs, U32, |n: &u32| *n
    <= crate::MAX_CONTAINER_GRACE_MS);
checked!(ForwardVsockPort, U32, |n: &u32| (1024..=65535).contains(n)
    && *n != 5000);
checked!(TcpPort, U16, |n: &u16| *n >= 1);
checked!(ContainerStateText, Text<16>, |s: &str| matches!(
    s,
    "running" | "frozen" | "exited"
));

pub struct ContainerOutputBytes;
impl Field for ContainerOutputBytes {
    type Value = Vec<u8>;
    fn read(r: &mut &[u8]) -> Result<Self::Value, Error> {
        Ok(bytes(r, super::MAX_CONTAINER_OUTPUT_BYTES)?.to_vec())
    }
    fn write(w: &mut Vec<u8>, v: &Self::Value) -> Result<(), Error> {
        write_bytes(w, v, super::MAX_CONTAINER_OUTPUT_BYTES)
    }
}

pub struct ContainerSummaryField;
impl Field for ContainerSummaryField {
    type Value = ContainerSummary;
    fn read(r: &mut &[u8]) -> Result<Self::Value, Error> {
        Ok(ContainerSummary {
            id: ContainerId::read(r)?,
            pid: U32::read(r)?,
            state: ContainerStateText::read(r)?,
            exit_code: ContainerExitCode::read(r)?,
            memory_current_bytes: U64::read(r)?,
        })
    }
    fn write(w: &mut Vec<u8>, v: &Self::Value) -> Result<(), Error> {
        ContainerId::write(w, &v.id)?;
        U32::write(w, &v.pid)?;
        ContainerStateText::write(w, &v.state)?;
        ContainerExitCode::write(w, &v.exit_code)?;
        U64::write(w, &v.memory_current_bytes)
    }
}

pub type ContainerSummaryList = List<ContainerSummaryField, 64>;

checked!(ContainerGeneration, U64, |v: &u64| *v >= 1);
checked!(ContainerWaitTimeoutMs, U32, |v: &u32| (1..=30_000)
    .contains(v));
checked!(ContainerHealthIntervalMs, U32, |v: &u32| (10..=1_000)
    .contains(v));
checked!(ContainerHealthProbeTimeoutMs, U32, |v: &u32| (50..=5_000)
    .contains(v));

checked!(ContainerMountSource, Text<1024>, |s: &str| {
    super::is_valid_container_mount_source(s)
});
checked!(ContainerMountTarget, Text<1024>, |s: &str| {
    super::is_valid_container_mount_target(s)
});

pub struct ContainerBindMountField;
impl Field for ContainerBindMountField {
    type Value = ContainerBindMount;
    fn read(r: &mut &[u8]) -> Result<Self::Value, Error> {
        Ok(ContainerBindMount {
            source: ContainerMountSource::read(r)?,
            target: ContainerMountTarget::read(r)?,
            readonly: Flag::read(r)?,
        })
    }
    fn write(w: &mut Vec<u8>, v: &Self::Value) -> Result<(), Error> {
        ContainerMountSource::write(w, &v.source)?;
        ContainerMountTarget::write(w, &v.target)?;
        Flag::write(w, &v.readonly)
    }
}

checked!(
    ContainerBindMountList,
    List<ContainerBindMountField, { super::MAX_CONTAINER_MOUNTS }>,
    |v: &Vec<ContainerBindMount>| {
        v.iter()
            .enumerate()
            .all(|(i, m)| v[..i].iter().all(|other| other.target != m.target))
    }
);

checked!(
    ContainerUser,
    Text<{ super::MAX_CONTAINER_USER_LEN }>,
    |s: &str| { super::is_valid_container_user(s) }
);

checked!(
    ContainerHost,
    Text<{ super::MAX_CONTAINER_HOST_LEN }>,
    |s: &str| { super::is_valid_container_host(s) }
);

checked!(
    ContainerHostList,
    List<ContainerHost, { super::MAX_CONTAINER_HOSTS }>,
    |v: &Vec<String>| {
        v.iter()
            .enumerate()
            .all(|(i, h)| v[..i].iter().all(|other| !other.eq_ignore_ascii_case(h)))
    }
);

checked!(ContainerLogTailLines, U32, |v: &u32| *v
    <= super::MAX_CONTAINER_LOG_TAIL_LINES);
checked!(ContainerLogMaxBytes, U32, |v: &u32| (1
    ..=super::MAX_CONTAINER_OUTPUT_BYTES as u32)
    .contains(v));
