//! Read-only JVM class scanner. No class loading, linking or execution. Only classify
//! literal, locally provable predicates. All other control flow stays uncertain.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Default, Serialize, Deserialize, Debug)]
pub(super) struct Code {
    pub classes: usize,
    pub major: u16,
    pub channels: Vec<Channel>,
    pub registries: BTreeSet<String>,
    pub client_calls: BTreeSet<String>,
    pub hooks: BTreeSet<String>,
}
#[derive(Serialize, Deserialize, Debug)]
pub(super) struct Channel {
    pub at: String,
    pub conditional: bool,
    pub api: String,
    pub name: Option<String>,
    pub client_requires_server: Option<bool>,
    pub server_requires_client: Option<bool>,
    pub protocol: Option<String>,
}
struct Bytes<'a>(&'a [u8]);
impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).context("truncated class")?;
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<usize> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into()?) as usize)
    }
    fn block(&mut self) -> Result<&'a [u8]> {
        let n = u32::from_be_bytes(self.take(4)?.try_into()?) as usize;
        self.take(n)
    }
    fn list(&mut self) -> Result<&'a [u8]> {
        let n = self.u16()?;
        self.take(n * 2)
    }
}
#[derive(Default, Copy, Clone)]
struct Entry<'a> {
    tag: u8,
    a: usize,
    b: usize,
    text: &'a str,
}
struct Pool<'a>(Vec<Entry<'a>>);
impl<'a> Pool<'a> {
    fn read(b: &mut Bytes<'a>) -> Result<Self> {
        let n = b.u16()?;
        ensure!(n > 0 && n <= b.0.len(), "invalid constant pool");
        let mut pool = vec![Entry::default(); n];
        let mut i = 1;
        while i < n {
            let tag = b.u8()?;
            let e = &mut pool[i];
            e.tag = tag;
            match tag {
                1 => {
                    let len = b.u16()?;
                    e.text = std::str::from_utf8(b.take(len)?).unwrap_or_default();
                }
                3 | 4 => {
                    b.take(4)?;
                }
                5 | 6 => {
                    b.take(8)?;
                    i += 1;
                }
                7 | 8 | 16 | 19 | 20 => e.a = b.u16()?,
                9..=12 | 17 | 18 => {
                    e.a = b.u16()?;
                    e.b = b.u16()?;
                }
                15 => {
                    e.a = b.u8()? as usize;
                    e.b = b.u16()?;
                }
                _ => bail!("unsupported class constant {tag}"),
            }
            i += 1;
        }
        Ok(Self(pool))
    }
    fn get(&self, i: usize) -> Entry<'a> {
        self.0.get(i).copied().unwrap_or_default()
    }
    fn text(&self, i: usize) -> &'a str {
        self.get(i).text
    }
    fn member(&self, i: usize) -> (&'a str, &'a str, &'a str) {
        let e = self.get(i);
        let nt = self.get(e.b);
        (self.text(self.get(e.a).a), self.text(nt.a), self.text(nt.b))
    }
    fn methods(&self, b: &mut Bytes<'a>, fields: bool) -> Result<Vec<(&'a str, &'a [u8])>> {
        let mut out = Vec::new();
        for _ in 0..b.u16()? {
            b.take(2)?;
            let name = self.text(b.u16()?);
            b.take(2)?;
            for _ in 0..b.u16()? {
                let key = self.text(b.u16()?);
                let data = b.block()?;
                if !fields && key == "Code" {
                    let mut code = Bytes(data);
                    code.take(4)?;
                    let bytes = code.block()?;
                    ensure!(bytes.len() <= 65535, "oversized method");
                    out.push((name, bytes));
                }
            }
        }
        Ok(out)
    }
}

// Decode instruction boundaries even when the operand happens to look like an opcode.
fn next(code: &[u8], pc: usize) -> Result<(usize, usize)> {
    let mut b = Bytes(&code[pc..]);
    let op = b.u8()?;
    let arg = match op {
        0x12 => b.u8()? as usize,
        0x13 | 0x14 | 0xb2..=0xb8 | 0xbb | 0xbd | 0xc0 | 0xc1 => b.u16()?,
        0xb9 | 0xba => {
            let a = b.u16()?;
            b.take(2)?;
            a
        }
        0xaa | 0xab => {
            b.take((4 - (pc + 1) % 4) % 4 + 4)?;
            let n = if op == 0xaa {
                let lo = i32::from_be_bytes(b.take(4)?.try_into()?) as i64;
                let hi = i32::from_be_bytes(b.take(4)?.try_into()?) as i64;
                (hi - lo + 1) * 4
            } else {
                i32::from_be_bytes(b.take(4)?.try_into()?) as i64 * 8
            };
            ensure!((0..=65535).contains(&n), "invalid switch");
            b.take(n as usize)?;
            0
        }
        0xc4 => {
            let wide = b.u8()?;
            b.take(if wide == 0x84 { 4 } else { 2 })?;
            0
        }
        _ => {
            b.take(match op {
                0x10 | 0x15..=0x19 | 0x36..=0x3a | 0xa9 | 0xbc => 1,
                0x11 | 0x84 | 0x99..=0xa8 | 0xc6 | 0xc7 => 2,
                0xc5 => 3,
                0xc8 | 0xc9 => 4,
                _ => 0,
            })?;
            0
        }
    };
    Ok((code.len() - b.0.len(), arg))
}

#[derive(Clone, Copy, Default)]
struct Predicate<'a> {
    required: Option<bool>,
    protocol: Option<&'a str>,
}
fn literal(x: &str) -> bool {
    !x.is_empty() && x.len() <= 128 && !x.contains(char::is_control)
}

pub(super) fn scan(bytes: &[u8], out: &mut Code) -> Result<()> {
    let mut b = Bytes(bytes);
    ensure!(b.take(4)? == [0xca, 0xfe, 0xba, 0xbe], "bad class magic");
    b.take(2)?;
    out.major = out.major.max(b.u16()? as u16);
    out.classes += 1;
    let cp = Pool::read(&mut b)?;
    let mut relevant = false;
    for e in &cp.0 {
        if e.tag != 7 {
            continue;
        }
        let s = cp.text(e.a);
        relevant |= s.starts_with("net/minecraftforge/network/NetworkRegistry")
            || s.ends_with("/DeferredRegister")
            || s.ends_with("/Registry")
            || s.ends_with("/RegisterEvent")
            || s.starts_with("net/minecraft/client/")
            || s.ends_with("/PayloadRegistrar")
            || s.ends_with("PlayNetworking")
            || s.ends_with("LoginNetworking");
        if matches!(
            s,
            "java/lang/instrument/Instrumentation"
                | "com/sun/tools/attach/VirtualMachine"
                | "sun/misc/Unsafe"
                | "jdk/internal/misc/Unsafe"
        ) {
            out.hooks.insert(s.to_owned());
        }
    }
    if !relevant {
        return Ok(());
    }
    b.take(2)?;
    let class = cp.text(cp.get(b.u16()?).a);
    ensure!(
        literal(class) || (!class.is_empty() && class.len() <= 512),
        "invalid class name"
    );
    b.take(2)?;
    b.list()?;
    cp.methods(&mut b, true)?;
    let methods = cp.methods(&mut b, false)?;
    let mut bootstrap = Vec::new();
    for _ in 0..b.u16()? {
        let key = cp.text(b.u16()?);
        let data = b.block()?;
        if key != "BootstrapMethods" {
            continue;
        }
        let mut bs = Bytes(data);
        for _ in 0..bs.u16()? {
            let factory = cp.member(cp.get(bs.u16()?).b).0;
            let args = bs.list()?;
            let handle = if factory == "java/lang/invoke/LambdaMetafactory" && args.len() >= 4 {
                cp.get(u16::from_be_bytes([args[2], args[3]]) as usize).b
            } else {
                0
            };
            bootstrap.push(cp.member(handle));
        }
    }
    for &(method, code) in &methods {
        let location = || format!("{class}.{}", method.chars().take(128).collect::<String>());
        let mut predicates = Vec::new();
        let mut builder = [Predicate::default(); 2];
        let mut strings = Vec::new();
        let mut last = None;
        let mut registry = None;
        let mut channel_id = None;
        let mut conditional = false;
        let mut payload = Predicate::default();
        let mut pc = 0;
        while pc < code.len() {
            let op = code[pc];
            let (end, i) = next(code, pc)?;
            pc = end;
            let prev = last.take();
            conditional |= matches!(op, 0x99..=0xa6 | 0xaa | 0xab | 0xc6 | 0xc7);
            if matches!(op, 0x12 | 0x13) && cp.get(i).tag == 8 {
                let s = cp.text(cp.get(i).a);
                if literal(s) {
                    strings.push(s);
                    last = Some(s);
                }
            }
            if !(0xb2..=0xba).contains(&op) {
                continue;
            }
            let (owner, name, desc) = cp.member(i);
            if owner.ends_with("/ResourceLocation")
                && matches!(name, "<init>" | "fromNamespaceAndPath" | "parse")
            {
                if desc.starts_with("(Ljava/lang/String;Ljava/lang/String;")
                    && strings.len() >= 2
                    && prev.is_some()
                {
                    channel_id = Some(format!(
                        "{}:{}",
                        strings[strings.len() - 2],
                        strings[strings.len() - 1]
                    ));
                } else if let Some(id) = prev.filter(|v| v.contains(':')) {
                    channel_id = Some(id.to_owned());
                }
                predicates.clear();
            } else if name == "locate"
                && desc.ends_with("/ResourceLocation;")
                && let Some(path) = prev
            {
                channel_id = Some(format!("?:{path}"));
                predicates.clear();
            }
            if op == 0xba && desc.ends_with(")Ljava/util/function/Predicate;") {
                let mut pred = Predicate::default();
                if let Some(&(target, f, _)) = bootstrap.get(cp.get(i).a) {
                    if (target, f) == ("java/lang/String", "equals") && prev.is_some() {
                        pred = Predicate {
                            required: Some(true),
                            protocol: prev,
                        };
                    } else if target == class
                        && f.starts_with("lambda$")
                        && methods.iter().any(|&(n, c)| n == f && c == [4, 0xac])
                    {
                        pred.required = Some(false);
                    }
                }
                predicates.push(pred);
            }
            if owner.ends_with("/RegisterPayloadHandlersEvent") && name == "registrar" {
                payload = Predicate {
                    required: Some(true),
                    protocol: prev,
                };
            } else if owner.ends_with("/PayloadRegistrar") {
                match name {
                    "optional" => payload.required = Some(false),
                    "versioned" => payload.protocol = prev,
                    _ => {}
                }
            }
            if owner == "net/minecraftforge/network/NetworkRegistry" && name == "acceptMissingOr" {
                if desc.starts_with("(Ljava/util/function/Predicate;") {
                    predicates.pop();
                }
                predicates.push(Predicate {
                    required: Some(false),
                    protocol: None,
                });
            }
            let direct = owner == "net/minecraftforge/network/NetworkRegistry"
                && matches!(name, "newSimpleChannel" | "newEventChannel");
            let build = owner == "net/minecraftforge/network/NetworkRegistry$ChannelBuilder";
            if build && matches!(name, "clientAcceptedVersions" | "serverAcceptedVersions") {
                builder[usize::from(name == "serverAcceptedVersions")] =
                    predicates.pop().unwrap_or_default();
            }
            let other = owner.ends_with("/PayloadRegistrar")
                && matches!(
                    name,
                    "playToClient"
                        | "playToServer"
                        | "playBidirectional"
                        | "commonToClient"
                        | "commonToServer"
                        | "commonBidirectional"
                        | "configurationToClient"
                        | "configurationToServer"
                        | "configurationBidirectional"
                )
                || (owner.ends_with("PlayNetworking") || owner.ends_with("LoginNetworking"))
                    && name == "registerGlobalReceiver";
            if direct
                || build
                    && matches!(
                        name,
                        "simpleChannel" | "eventNetworkChannel" | "createNetworkInstance"
                    )
                || other
            {
                let [cl, sv] = if direct && predicates.len() == 2 {
                    [predicates[0], predicates[1]]
                } else if build {
                    builder
                } else if owner.ends_with("/PayloadRegistrar") {
                    [payload; 2]
                } else {
                    Default::default()
                };
                if out.channels.len() < 128 {
                    out.channels.push(Channel {
                        at: location(),
                        conditional,
                        api: format!("{}.{}", owner.rsplit('/').next().unwrap_or("network"), name),
                        name: channel_id.take(),
                        client_requires_server: cl.required,
                        server_requires_client: sv.required,
                        protocol: cl
                            .protocol
                            .filter(|p| Some(*p) == sv.protocol)
                            .map(str::to_owned),
                    });
                }
                strings.clear();
                predicates.clear();
                builder = Default::default();
                // Local variables or helper methods can switch to a different registrar.
                payload = Predicate::default();
            }
            if op == 0xb2
                && (owner.ends_with("/ForgeRegistries")
                    || owner.ends_with("/Registries")
                    || owner.ends_with("/BuiltInRegistries"))
                && matches!(
                    name,
                    "ITEMS"
                        | "BLOCKS"
                        | "ENTITY_TYPES"
                        | "BLOCK_ENTITY_TYPES"
                        | "MENU_TYPES"
                        | "MOB_EFFECTS"
                        | "ENCHANTMENTS"
                        | "POTIONS"
                        | "FLUIDS"
                        | "ITEM"
                        | "BLOCK"
                        | "ENTITY_TYPE"
                        | "MENU"
                        | "RECIPE_SERIALIZERS"
                        | "PARTICLE_TYPES"
                        | "SOUND_EVENTS"
                )
            {
                registry = Some(name);
            }
            if (owner.ends_with("/DeferredRegister") && name == "create"
                || (owner.ends_with("/Registry") || owner.ends_with("/RegisterEvent"))
                    && name == "register")
                && let Some(kind) = registry.take()
                && out.registries.len() < 100
            {
                out.registries.insert(format!("{kind} at {}", location()));
            }
            if owner.starts_with("net/minecraft/client/")
                && matches!(
                    method,
                    "<clinit>" | "<init>" | "onInitialize" | "commonSetup" | "onInitializeServer"
                )
                && out.client_calls.len() < 64
            {
                out.client_calls.insert(format!(
                    "{} -> {}",
                    location(),
                    owner.chars().take(180).collect::<String>()
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn utf(bytes: &mut Vec<u8>, s: &str) {
        bytes.push(1);
        bytes.extend((s.len() as u16).to_be_bytes());
        bytes.extend(s.as_bytes());
    }
    // A compact constant pool and Code/BootstrapMethods attributes. The scan
    // must use actual call sites, even when both APIs occur in the same pool.
    fn channel_class(code: &[u8]) -> Vec<u8> {
        let mut b = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 61, 0, 31];
        utf(&mut b, "test/Network");
        b.extend([7, 0, 1]); // 2
        utf(&mut b, "<clinit>");
        utf(&mut b, "Code");
        utf(&mut b, "BootstrapMethods");
        utf(&mut b, "net/minecraftforge/network/NetworkRegistry");
        b.extend([7, 0, 6]); // 7
        utf(&mut b, "newSimpleChannel");
        utf(&mut b, "()V");
        b.extend([12, 0, 8, 0, 9, 10, 0, 7, 0, 10]); // 11
        utf(&mut b, "1");
        b.extend([8, 0, 12]); // 13
        utf(&mut b, "java/lang/invoke/LambdaMetafactory");
        b.extend([7, 0, 14, 10, 0, 15, 0, 10, 15, 6, 0, 16]); // 17
        utf(&mut b, "java/lang/String");
        b.extend([7, 0, 18]);
        utf(&mut b, "equals");
        b.extend([12, 0, 20, 0, 9, 10, 0, 19, 0, 21, 15, 5, 0, 22]); // 23
        utf(&mut b, "(Ljava/lang/String;)Ljava/util/function/Predicate;");
        b.extend([12, 0, 20, 0, 24, 18, 0, 0, 0, 25]); // 26
        utf(&mut b, "acceptMissingOr");
        utf(
            &mut b,
            "(Ljava/util/function/Predicate;)Ljava/util/function/Predicate;",
        );
        b.extend([12, 0, 27, 0, 28, 10, 0, 7, 0, 29]); // 30
        b.extend([
            0, 1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 1, 0, 8, 0, 3, 0, 9, 0, 1, 0, 4,
        ]);
        b.extend((code.len() as u32 + 12).to_be_bytes());
        b.extend([0, 4, 0, 0]);
        b.extend((code.len() as u32).to_be_bytes());
        b.extend(code);
        b.extend([
            0, 0, 0, 0, 0, 1, 0, 5, 0, 0, 0, 10, 0, 1, 0, 17, 0, 2, 0, 0, 0, 23,
        ]);
        b
    }
    #[test]
    fn distinguishes_strict_optional_guarded_and_unused_registrations() {
        let mut out = Code::default();
        let predicate = [0x12, 13, 0xba, 0, 26, 0, 0];
        let mut body = predicate.to_vec();
        body.extend([0xb8, 0, 30]); // acceptMissingOr
        body.extend(predicate);
        body.extend([0xb8, 0, 11, 0xb1]);
        scan(&channel_class(&body), &mut out).unwrap();
        assert_eq!(out.channels[0].client_requires_server, Some(false));
        assert_eq!(out.channels[0].server_requires_client, Some(true));
        scan(&channel_class(&[0x11, 0xb8, 0x0b, 0xb1]), &mut out).unwrap();
        assert_eq!(out.channels.len(), 1);
        let mut guarded = vec![0x99, 0, 20];
        guarded.extend(predicate);
        guarded.extend(predicate);
        guarded.extend([0xb8, 0, 11, 0xb1]);
        scan(&channel_class(&guarded), &mut out).unwrap();
        assert!(out.channels[1].conditional);
        assert_eq!(out.channels[1].protocol.as_deref(), Some("1"));
        assert!(scan(&channel_class(&[0xb8, 0]), &mut out).is_err());
    }
}
