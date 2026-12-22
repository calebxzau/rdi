use super::super::ScanContext;
use super::class::{Attribute, Class, Member};
use super::jvm::{Bytes, Pool};
use super::{ClassScanError, clip, fits};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};

pub(super) fn scan(
    class: &Class,
    path: &str,
    class_name: &str,
    ctx: &mut ScanContext,
    args: &Value,
) -> std::result::Result<(), ClassScanError> {
    let method = args["method"].as_str();
    let mut reader = AnnotationReader {
        pool: &class.pool,
        path,
        class_name,
        ctx,
        query: args["query"].as_str(),
    };
    if method.is_none() {
        reader.attributes("class", None, &class.annotations)?;
        for member in &class.fields {
            reader.attributes("field", Some(member), &member.annotations)?;
        }
    }
    for member in &class.methods {
        if method.is_none_or(|method| member.name(&class.pool) == method) {
            reader.attributes("method", Some(member), &member.annotations)?;
        }
    }
    Ok(())
}

struct AnnotationReader<'a, 'b> {
    pool: &'a Pool<'a>,
    path: &'a str,
    class_name: &'a str,
    ctx: &'b mut ScanContext,
    query: Option<&'a str>,
}

impl AnnotationReader<'_, '_> {
    fn attributes(
        &mut self,
        location: &str,
        member: Option<&Member>,
        attributes: &[Attribute],
    ) -> std::result::Result<(), ClassScanError> {
        for attribute in attributes {
            self.ctx.check()?;
            let mut bytes = Bytes(attribute.data);
            let parameters = attribute.name.contains("Parameter");
            let groups = if parameters { bytes.u8()? as usize } else { 1 };
            for group in 0..groups {
                for index in 0..bytes.u16()? {
                    if index % 64 == 0 {
                        self.ctx.check()?;
                    }
                    let mut display = Display {
                        nodes: 48,
                        chars: 2048,
                        truncated: false,
                    };
                    let annotation = self.pool.utf8(bytes.u16()?)?;
                    let name = annotation
                        .strip_prefix('L')
                        .and_then(|s| s.strip_suffix(';'))
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| anyhow::anyhow!("invalid annotation type"))?
                        .replace('/', ".");
                    let values = self.elements(&mut bytes, 0, &mut display)?;
                    if fits(self.query, [annotation, &name]) {
                        let member_name = member.map(|m| m.name(self.pool));
                        let descriptor = member.map(|m| m.descriptor(self.pool));
                        let location = if parameters { "parameter" } else { location };
                        let class_name_display = clip(self.class_name, 1024);
                        let name_display = clip(&name, 1024);
                        let annotation_display = clip(annotation, 1024);
                        let member_display = member_name.map(|n| clip(n, 512));
                        let desc_display = descriptor.map(|d| clip(d, 1024));
                        self.ctx.push(json!({
                            "path": self.path, "class_name": class_name_display, "location": location,
                            "member": member_display, "descriptor": desc_display,
                            "parameter_index": parameters.then_some(group), "annotation_index": index,
                            "attribute": attribute.name, "annotation": name_display,
                            "annotation_descriptor": annotation_display,
                            "values": values, "values_truncated": display.truncated,
                            "truncated": class_name_display != self.class_name || name_display != name
                                || annotation_display != annotation || member_display != member_name || desc_display != descriptor,
                        }))?;
                    }
                }
            }
            if !bytes.0.is_empty() {
                return Err(ClassScanError::Malformed);
            }
        }
        Ok(())
    }

    fn elements(
        &self,
        bytes: &mut Bytes,
        depth: usize,
        display: &mut Display,
    ) -> Result<Vec<Value>> {
        let mut elements = Vec::new();
        for _ in 0..bytes.u16()? {
            let name = self.pool.utf8(bytes.u16()?)?;
            let rendered = display.node();
            let value = self.value(bytes, depth + 1, display)?;
            if rendered {
                elements.push(json!({"name": display.text(name), "value": value}));
            }
        }
        Ok(elements)
    }

    fn value(&self, bytes: &mut Bytes, depth: usize, display: &mut Display) -> Result<Value> {
        ensure!(depth <= 32, "annotation nesting limit exceeded");
        let render = display.node();
        let tag = bytes.u8()?;
        let value = match tag {
            b's' | b'c' => {
                let text = self.pool.utf8(bytes.u16()?)?;
                if render {
                    json!(display.text(text))
                } else {
                    Value::Null
                }
            }
            b'e' => {
                let descriptor = self.pool.utf8(bytes.u16()?)?;
                let constant = self.pool.utf8(bytes.u16()?)?;
                if render {
                    json!({"descriptor": display.text(descriptor), "constant": display.text(constant)})
                } else {
                    Value::Null
                }
            }
            b'@' => {
                let descriptor = self.pool.utf8(bytes.u16()?)?;
                let values = self.elements(bytes, depth, display)?;
                if render {
                    json!({"descriptor": display.text(descriptor), "values": values})
                } else {
                    Value::Null
                }
            }
            b'[' => {
                let mut values = Vec::new();
                for _ in 0..bytes.u16()? {
                    let child = self.value(bytes, depth + 1, display)?;
                    if render && !child.is_null() {
                        values.push(child);
                    }
                }
                Value::Array(values)
            }
            b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' => {
                let entry = self.pool.get(bytes.u16()?);
                let expected = match tag {
                    b'F' => 4,
                    b'J' => 5,
                    b'D' => 6,
                    _ => 3,
                };
                ensure!(
                    entry.tag == expected,
                    "invalid annotation constant reference"
                );
                if render {
                    match tag {
                        b'F' => json!(f32::from_bits(entry.bits as u32).to_string()),
                        b'J' => json!(entry.bits as i64),
                        b'D' => json!(f64::from_bits(entry.bits).to_string()),
                        b'Z' => json!(entry.bits != 0),
                        _ => json!(entry.bits as i32),
                    }
                } else {
                    Value::Null
                }
            }
            _ => bail!("invalid annotation element tag"),
        };
        Ok(if render {
            json!({"tag": (tag as char).to_string(), "value": value})
        } else {
            Value::Null
        })
    }
}

struct Display {
    nodes: usize,
    chars: usize,
    truncated: bool,
}

impl Display {
    fn node(&mut self) -> bool {
        if let Some(nodes) = self.nodes.checked_sub(1) {
            self.nodes = nodes;
            true
        } else {
            self.truncated = true;
            false
        }
    }

    fn text<'a>(&mut self, value: &'a str) -> &'a str {
        let short = clip(value, self.chars.min(512));
        self.chars -= short.chars().count();
        self.truncated |= short != value;
        short
    }
}
