use super::super::ScanContext;
use super::class::{Class, Instruction, Member, type_width};
use super::{ClassScanError, clip, fits, symbol};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::HashMap;

const BASE: &str = "net/neoforged/neoforge/registries/DeferredRegister";
const ITEMS: &str = "net/neoforged/neoforge/registries/DeferredRegister$Items";
const BLOCKS: &str = "net/neoforged/neoforge/registries/DeferredRegister$Blocks";
const ITEM_DESC: &str = "Lnet/neoforged/neoforge/registries/DeferredRegister$Items;";
const BLOCK_DESC: &str = "Lnet/neoforged/neoforge/registries/DeferredRegister$Blocks;";
const BASE_DESC: &str = "Lnet/neoforged/neoforge/registries/DeferredRegister;";
const ITEM_RETURN: &str = "Lnet/neoforged/neoforge/registries/DeferredItem;";
const BLOCK_RETURN: &str = "Lnet/neoforged/neoforge/registries/DeferredBlock;";
const HOLDER_RETURN: &str = "Lnet/neoforged/neoforge/registries/DeferredHolder;";
const STRING: &str = "Ljava/lang/String;";
const FUNCTION: &str = "Ljava/util/function/Function;";
const SUPPLIER: &str = "Ljava/util/function/Supplier;";
const ITEM_PROPERTIES: &str = "Lnet/minecraft/world/item/Item$Properties;";
const BLOCK_PROPERTIES: &str = "Lnet/minecraft/world/level/block/state/BlockBehaviour$Properties;";
const BLOCK_HOLDER: &str = "Lnet/minecraft/core/Holder;";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Item,
    Block,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Item => "item",
            Self::Block => "block",
        }
    }
}

type Target<'a> = (&'a str, &'a str, &'a str);
type Field<'a> = (&'a str, &'a str);

#[derive(Clone, Copy)]
struct Api {
    kind: Option<Kind>,
    literal_name: bool,
}

fn suffix(parts: &[&str], mut rest: &str) -> bool {
    for part in parts {
        let Some(next) = rest.strip_prefix(part) else {
            return false;
        };
        rest = next;
    }
    rest.is_empty()
}

fn factory((owner, name, desc): Target) -> Option<Kind> {
    if owner != BASE {
        return None;
    }
    let (kind, ret) = match name {
        "createItems" => (Kind::Item, ITEM_DESC),
        "createBlocks" => (Kind::Block, BLOCK_DESC),
        _ => return None,
    };
    suffix(&["(", STRING, ")", ret], desc).then_some(kind)
}

fn registration((owner, name, desc): Target) -> Option<Api> {
    let kind = match owner {
        ITEMS => Some(Kind::Item),
        BLOCKS => Some(Kind::Block),
        BASE => None,
        _ => return None,
    };
    let (params, ret) = desc.strip_prefix('(')?.split_once(')')?;
    let literal = params.strip_prefix(STRING);
    let holder_based = kind == Some(Kind::Item)
        && name == "registerSimpleBlockItem"
        && ret == ITEM_RETURN
        && params
            .strip_prefix(BLOCK_HOLDER)
            .is_some_and(|p| p.is_empty() || p == ITEM_PROPERTIES);
    if holder_based {
        return Some(Api {
            kind,
            literal_name: false,
        });
    }
    let tail = literal?;
    let valid = match (kind, name) {
        (_, "register") => {
            matches!(tail, SUPPLIER | FUNCTION)
                && (ret == HOLDER_RETURN
                    || kind == Some(Kind::Item) && ret == ITEM_RETURN
                    || kind == Some(Kind::Block) && ret == BLOCK_RETURN)
        }
        (Some(Kind::Item), "registerItem") => {
            ret == ITEM_RETURN && (tail == FUNCTION || suffix(&[FUNCTION, ITEM_PROPERTIES], tail))
        }
        (Some(Kind::Item), "registerSimpleItem") => {
            ret == ITEM_RETURN && (tail.is_empty() || tail == ITEM_PROPERTIES)
        }
        (Some(Kind::Item), "registerSimpleBlockItem") => {
            ret == ITEM_RETURN && (tail == SUPPLIER || suffix(&[SUPPLIER, ITEM_PROPERTIES], tail))
        }
        (Some(Kind::Block), "registerBlock") => {
            ret == BLOCK_RETURN && (tail == FUNCTION || suffix(&[FUNCTION, BLOCK_PROPERTIES], tail))
        }
        (Some(Kind::Block), "registerSimpleBlock") => {
            ret == BLOCK_RETURN && (tail.is_empty() || tail == BLOCK_PROPERTIES)
        }
        _ => false,
    };
    valid.then_some(Api {
        kind,
        literal_name: true,
    })
}

#[derive(Clone, Copy)]
struct Registrar<'a> {
    kind: Kind,
    namespace: &'a str,
    factory_offset: usize,
    factory_target: Target<'a>,
    field: Option<Field<'a>>,
    field_offset: Option<usize>,
}

#[derive(Clone, Copy)]
enum Slot<'a> {
    Unknown,
    Wide,
    Literal(&'a str),
    Registrar(Registrar<'a>),
}

impl Slot<'_> {
    fn width(self) -> usize {
        if matches!(self, Self::Wide) { 2 } else { 1 }
    }
}

struct Stack<'a> {
    slots: Vec<Slot<'a>>,
    refs: HashMap<usize, Slot<'a>>,
}

impl<'a> Stack<'a> {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            refs: HashMap::new(),
        }
    }

    fn pop(&mut self, width: usize) -> Option<Slot<'a>> {
        self.slots.pop().filter(|slot| slot.width() == width)
    }

    fn discard(&mut self, widths: &[usize]) -> Option<()> {
        for &width in widths {
            self.pop(width)?;
        }
        Some(())
    }

    fn unknown(&mut self, width: usize) {
        match width {
            1 => self.slots.push(Slot::Unknown),
            2 => self.slots.push(Slot::Wide),
            _ => {}
        }
    }

    fn effect(&mut self, pop: &[usize], push: usize) -> Option<()> {
        self.discard(pop)?;
        self.unknown(push);
        Some(())
    }

    fn arg_widths(mut desc: &str) -> Option<(Vec<usize>, usize)> {
        desc = desc.strip_prefix('(')?;
        let mut args = Vec::new();
        let mut slots = 0;
        while !desc.starts_with(')') {
            let width = type_width(&mut desc, false).ok()?;
            slots += width;
            if slots > 255 {
                return None;
            }
            args.push(width);
        }
        desc = desc.strip_prefix(')')?;
        let width = type_width(&mut desc, true).ok()?;
        desc.is_empty().then_some((args, width))
    }

    fn arguments(&mut self, desc: &str) -> Option<(Slot<'a>, usize)> {
        let (args, ret) = Self::arg_widths(desc)?;
        let mut first = Slot::Unknown;
        for width in args.into_iter().rev() {
            first = self.pop(width)?;
        }
        Some((first, ret))
    }

    fn position(&self, mut width: usize) -> Option<usize> {
        let mut index = self.slots.len();
        while width > 0 {
            index = index.checked_sub(1)?;
            width = width.checked_sub(self.slots[index].width())?;
        }
        Some(index)
    }

    fn duplicate(&mut self, top_width: usize, below_width: usize) -> Option<()> {
        let top = self.position(top_width)?;
        let below = self.position(top_width + below_width)?;
        let values = self.slots[top..].to_vec();
        self.slots.splice(below..below, values);
        Some(())
    }

    fn var(&mut self, opcode: u8, index: usize) -> Option<()> {
        match opcode {
            0x15 | 0x17 => self.unknown(1),
            0x16 | 0x18 => self.unknown(2),
            0x19 => self
                .slots
                .push(self.refs.get(&index).copied().unwrap_or(Slot::Unknown)),
            0x36 | 0x38 => {
                self.pop(1)?;
                self.refs.remove(&index);
            }
            0x37 | 0x39 => {
                self.pop(2)?;
                self.refs.remove(&index);
                self.refs.remove(&(index + 1));
            }
            0x3a => {
                let slot = self.pop(1)?;
                self.refs.insert(index, slot);
            }
            0x84 => {
                self.refs.remove(&index);
            }
            _ => return None,
        }
        Some(())
    }

    // Model JVM stack widths and preserve provenance only through direct copies.
    // Any unsupported operation abandons the current method's remaining data flow.
    fn step(&mut self, class: &'a Class, code: &[u8], insn: &Instruction) -> Option<()> {
        let opcode = insn.opcode;
        let pc = insn.offset;
        match opcode {
            0x00 => {}
            0x01..=0x08 | 0x0b..=0x0d | 0x10 | 0x11 | 0xbb => self.unknown(1),
            0x09..=0x0a | 0x0e..=0x0f | 0x14 => self.unknown(2),
            0x12 | 0x13 => {
                let literal = insn.string(&class.pool).ok()?;
                self.slots
                    .push(literal.map_or(Slot::Unknown, Slot::Literal));
            }
            0x15..=0x19 | 0x36..=0x3a | 0x84 => self.var(opcode, code[pc + 1] as usize)?,
            0x1a..=0x2d => self.var(0x15 + (opcode - 0x1a) / 4, ((opcode - 0x1a) % 4) as usize)?,
            0x3b..=0x4e => self.var(0x36 + (opcode - 0x3b) / 4, ((opcode - 0x3b) % 4) as usize)?,
            0x2f | 0x31 => self.effect(&[1, 1], 2)?,
            0x2e..=0x35 => self.effect(&[1, 1], 1)?,
            0x50 | 0x52 => self.discard(&[2, 1, 1])?,
            0x4f..=0x56 => self.discard(&[1, 1, 1])?,
            0x57 => self.discard(&[1])?,
            0x58 => {
                self.slots.truncate(self.position(2)?);
            }
            0x59 => self.duplicate(1, 0)?,
            0x5a => self.duplicate(1, 1)?,
            0x5b => self.duplicate(1, 2)?,
            0x5c => self.duplicate(2, 0)?,
            0x5d => self.duplicate(2, 1)?,
            0x5e => self.duplicate(2, 2)?,
            0x5f => {
                let top = self.pop(1)?;
                let below = self.pop(1)?;
                self.slots.extend([top, below]);
            }
            0x60..=0x73 => {
                let width = 1 + (opcode as usize & 1);
                self.effect(&[width, width], width)?;
            }
            0x74..=0x77 => {
                let width = 1 + (opcode as usize & 1);
                self.effect(&[width], width)?;
            }
            0x78..=0x7d => {
                let width = 1 + (opcode as usize & 1);
                self.effect(&[1, width], width)?;
            }
            0x7e..=0x83 => {
                let width = 1 + (opcode as usize & 1);
                self.effect(&[width, width], width)?;
            }
            0x85 | 0x87 | 0x8c | 0x8d => self.effect(&[1], 2)?,
            0x86 | 0x8b | 0x91..=0x93 => self.effect(&[1], 1)?,
            0x88 | 0x89 | 0x8e | 0x90 => self.effect(&[2], 1)?,
            0x8a | 0x8f => self.effect(&[2], 2)?,
            0x94 | 0x97 | 0x98 => self.effect(&[2, 2], 1)?,
            0x95 | 0x96 => self.effect(&[1, 1], 1)?,
            0xb4..=0xb5 => {
                let (_, _, mut desc) = class.pool.symbol(insn.operand, &[9]).ok()?;
                let width = type_width(&mut desc, false).ok()?;
                if !desc.is_empty() {
                    return None;
                }
                if opcode == 0xb4 {
                    self.effect(&[1], width)?;
                } else {
                    self.discard(&[width, 1])?;
                }
            }
            0xba => {
                let constant = class.pool.get(insn.operand);
                if constant.tag != 18 {
                    return None;
                }
                let (_, desc) = class.pool.name_and_type(constant.b).ok()?;
                let (_, ret) = self.arguments(desc)?;
                self.unknown(ret);
            }
            0xbc..=0xbe | 0xc1 => self.effect(&[1], 1)?,
            0xc0 => {
                let value = self.pop(1)?;
                self.slots.push(value);
            }
            0xc2..=0xc3 => self.discard(&[1])?,
            0xc4 => self.var(
                code[pc + 1],
                u16::from_be_bytes([code[pc + 2], code[pc + 3]]) as usize,
            )?,
            0xc5 => {
                for _ in 0..code[pc + 3] {
                    self.pop(1)?;
                }
                self.unknown(1);
            }
            _ => return None,
        }
        Some(())
    }
}

fn branched(opcode: u8, code: &[u8], offset: usize) -> bool {
    matches!(opcode, 0x99..=0xab | 0xc6..=0xc9) || opcode == 0xc4 && code[offset + 1] == 0xa9
}

pub(super) fn scan(
    class: &Class,
    path: &str,
    ctx: &mut ScanContext,
    args: &Value,
) -> std::result::Result<(), ClassScanError> {
    // Match field identity by symbol even when a class uses duplicate constant-pool entries.
    // A final field with multiple writes is untrusted even if the writes use the same namespace.
    let mut writes: HashMap<_, usize> = class
        .fields
        .iter()
        .filter(|f| f.flags & 0x0018 == 0x0018)
        .filter(|f| {
            matches!(
                f.descriptor(&class.pool),
                ITEM_DESC | BLOCK_DESC | BASE_DESC
            )
        })
        .map(|f| ((f.name(&class.pool), f.descriptor(&class.pool)), 0))
        .collect();
    let mut methods = Vec::with_capacity(class.methods.len());
    let mut clinit = None;
    for (index, member) in class.methods.iter().enumerate() {
        ctx.check()?;
        let is_init =
            member.name(&class.pool) == "<clinit>" && member.descriptor(&class.pool) == "()V";
        if is_init && clinit.replace(index).is_some() {
            return Err(ClassScanError::Malformed);
        }
        let mut conditional = false;
        let mut has_registration = false;
        if let Some(code) = &member.code {
            conditional = code.exception_handlers;
            for (step, insn) in code.instructions().enumerate() {
                if step % 256 == 0 {
                    ctx.check()?;
                }
                let insn = insn?;
                conditional |= branched(insn.opcode, code.bytes, insn.offset);
                if insn.opcode == 0xb3 {
                    let (owner, name, desc) = class.pool.symbol(insn.operand, &[9])?;
                    if owner == class.name()
                        && let Some(n) = writes.get_mut(&(name, desc))
                    {
                        *n += 1;
                    }
                }
                let target = insn.call(&class.pool)?;
                has_registration |=
                    matches!(insn.opcode, 0xb6 | 0xb7) && target.and_then(registration).is_some();
            }
        }
        methods.push((conditional, has_registration));
    }
    if !methods
        .iter()
        .any(|&(_, has_registration)| has_registration)
    {
        return Ok(());
    }
    let mut fields = HashMap::new();
    if let Some(index) = clinit {
        let mut inspection = Inspection {
            class,
            path,
            ctx,
            args,
            writes: &writes,
            fields: &mut fields,
        };
        inspection.method(&class.methods[index], methods[index].0, true, false)?;
    }
    for (index, (member, (conditional, has_registration))) in
        class.methods.iter().zip(methods).enumerate()
    {
        if !has_registration {
            continue;
        }
        let is_init = Some(index) == clinit;
        // Observe static values only after their stores when examining <clinit> itself.
        let mut initializer_fields = HashMap::new();
        let mut inspection = Inspection {
            class,
            path,
            ctx,
            args,
            writes: &writes,
            fields: if is_init {
                &mut initializer_fields
            } else {
                &mut fields
            },
        };
        inspection.method(member, conditional, is_init, true)?;
    }
    Ok(())
}

struct Inspection<'a, 'b> {
    class: &'a Class<'a>,
    path: &'a str,
    ctx: &'b mut ScanContext,
    args: &'a Value,
    writes: &'b HashMap<Field<'a>, usize>,
    fields: &'b mut HashMap<Field<'a>, Registrar<'a>>,
}

impl<'a> Inspection<'a, '_> {
    fn method(
        &mut self,
        member: &Member,
        conditional: bool,
        clinit: bool,
        emit: bool,
    ) -> std::result::Result<(), ClassScanError> {
        let Some(code) = &member.code else {
            return Ok(());
        };
        let mut stack = (!conditional).then(Stack::new);
        for (step, insn) in code.instructions().enumerate() {
            if step % 256 == 0 {
                self.ctx.check()?;
            }
            let insn = insn?;
            if let Some(target) = insn.call(&self.class.pool)? {
                let mut first = Slot::Unknown;
                let mut receiver = Slot::Unknown;
                if let Some(s) = &mut stack {
                    if let Some((arg, ret)) = s.arguments(target.2)
                        && let Some(object) = if insn.opcode == 0xb8 {
                            Some(Slot::Unknown)
                        } else {
                            s.pop(1)
                        }
                    {
                        first = arg;
                        receiver = object;
                        if insn.opcode == 0xb8
                            && let Some(kind) = factory(target)
                            && let Slot::Literal(namespace) = first
                        {
                            s.slots.push(Slot::Registrar(Registrar {
                                kind,
                                namespace,
                                factory_offset: insn.offset,
                                factory_target: target,
                                field: None,
                                field_offset: None,
                            }));
                        } else {
                            s.unknown(ret);
                        }
                    } else {
                        stack = None;
                    }
                }
                if emit
                    && matches!(insn.opcode, 0xb6 | 0xb7)
                    && let Some(api) = registration(target)
                {
                    let name = match first {
                        Slot::Literal(s) if api.literal_name => Some(s),
                        _ => None,
                    };
                    let registrar = match receiver {
                        Slot::Registrar(src)
                            if insn.opcode == 0xb6 && api.kind.is_none_or(|k| k == src.kind) =>
                        {
                            Some(src)
                        }
                        _ => None,
                    };
                    self.result(member, &insn, target, api, registrar, name, conditional)?;
                }
            } else if let Some(s) = &mut stack {
                let proven = if matches!(insn.opcode, 0xb2 | 0xb3) {
                    self.static_field(s, &insn, clinit)?
                } else {
                    s.step(self.class, code.bytes, &insn).is_some()
                };
                if !proven {
                    stack = None;
                }
            }
        }
        Ok(())
    }

    fn static_field(
        &mut self,
        stack: &mut Stack<'a>,
        insn: &Instruction,
        clinit: bool,
    ) -> Result<bool> {
        let (owner, name, desc) = self.class.pool.symbol(insn.operand, &[9])?;
        let mut field_type = desc;
        let width = type_width(&mut field_type, false)?;
        ensure!(field_type.is_empty(), "invalid field descriptor");
        if insn.opcode == 0xb2 {
            if owner == self.class.name()
                && let Some(registrar) = self.fields.get(&(name, desc))
            {
                stack.slots.push(Slot::Registrar(*registrar));
            } else {
                stack.unknown(width);
            }
        } else {
            let Some(value) = stack.pop(width) else {
                return Ok(false);
            };
            if clinit
                && owner == self.class.name()
                && self.writes.get(&(name, desc)) == Some(&1)
                && let Slot::Registrar(mut registrar) = value
                && (desc == BASE_DESC
                    || desc == ITEM_DESC && registrar.kind == Kind::Item
                    || desc == BLOCK_DESC && registrar.kind == Kind::Block)
            {
                registrar.field = Some((name, desc));
                registrar.field_offset = Some(insn.offset);
                self.fields.insert((name, desc), registrar);
            }
        }
        Ok(true)
    }

    fn result(
        &mut self,
        member: &Member,
        insn: &Instruction,
        target: Target,
        api: Api,
        registrar: Option<Registrar>,
        name: Option<&str>,
        conditional: bool,
    ) -> std::result::Result<(), ClassScanError> {
        let kind = api.kind.or(registrar.map(|r| r.kind)).map(Kind::name);
        let requested_kind = self.args["kind"].as_str();
        if matches!((requested_kind, kind), (Some(requested), Some(actual)) if requested != actual)
        {
            return Ok(());
        }
        let namespace = registrar.map(|r| r.namespace);
        let (id, reason) = match (registrar, name) {
            (Some(src), Some(name)) if valid_parts(src.namespace, name) => {
                (Some(format!("{}:{name}", src.namespace)), None)
            }
            (Some(_), Some(_)) => (None, Some("invalid_resource_id")),
            _ if conditional => (None, Some("branch_or_exception_handler")),
            _ if registrar.is_none() => (None, Some("unproven_registrar")),
            _ if !api.literal_name => (None, Some("holder_based_name")),
            _ => (None, Some("unproven_registry_name")),
        };
        if id.is_none() {
            self.ctx.unresolved("unresolved_registration", self.path);
        }
        if requested_kind.is_some() && kind.is_none()
            || self.args["resource_id"]
                .as_str()
                .is_some_and(|value| id.as_deref() != Some(value))
        {
            return Ok(());
        }
        let method = member.name(&self.class.pool);
        let descriptor = member.descriptor(&self.class.pool);
        let class_name = self.class.name().replace('/', ".");
        let target = symbol(target);
        let query = self.args["query"].as_str();
        if !fits(
            query,
            [
                id.as_deref().unwrap_or_default(),
                name.unwrap_or_default(),
                namespace.unwrap_or_default(),
                &class_name,
                method,
                descriptor,
                &target,
            ],
        ) {
            return Ok(());
        }
        let source = registrar.map(|r| {
            let (field, field_descriptor) = r.field.map_or((None, None), |(n, d)| {
                (Some(clip(n, 1024)), Some(clip(d, 1024)))
            });
            json!({
                "class_name": clip(&class_name, 1024),
                "method": if field.is_some() { "<clinit>" } else { clip(method, 512) },
                "descriptor": if field.is_some() { "()V" } else { clip(descriptor, 1024) },
                "offset": r.factory_offset,
                "target": symbol(r.factory_target),
                "field": field,
                "field_descriptor": field_descriptor,
                "field_store_offset": r.field_offset,
            })
        });
        self.ctx.push(json!({
            "path": self.path,
            "class_name": clip(&class_name, 1024),
            "method": clip(method, 512),
            "descriptor": clip(descriptor, 1024),
            "offset": insn.offset,
            "target": clip(&target, 2048),
            "evidence": if id.is_some() { "registration_declaration" } else { "unresolved_registration" },
            "kind": kind,
            "resource_id": id,
            "known_name": name.map(|n| clip(n, 256)),
            "known_namespace": namespace.map(|n| clip(n, 256)),
            "reason": reason,
            "registrar": source,
            "truncated": class_name != clip(&class_name, 1024) || method != clip(method, 512)
                || descriptor != clip(descriptor, 1024) || target != clip(&target, 2048)
                || name.is_some_and(|n| n != clip(n, 256)) || namespace.is_some_and(|n| n != clip(n, 256))
                || registrar.and_then(|r| r.field).is_some_and(|(n, d)| n != clip(n, 1024) || d != clip(d, 1024)),
        }))?;
        Ok(())
    }
}

fn valid_parts(namespace: &str, path: &str) -> bool {
    let common =
        |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-');
    !namespace.is_empty()
        && !path.is_empty()
        && namespace.len() + path.len() < 256
        && namespace.bytes().all(common)
        && path.bytes().all(|b| common(b) || b == b'/')
}
