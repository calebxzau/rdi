use super::resources::{
    CONDITIONS_KEY, Conditions, Evidence, child, conditional_document, element, explicit_id,
};
use super::{InspectError, clip};
use serde_json::{Value, json};

struct Recipe<'a> {
    id: Option<&'a str>,
    recipe_type: Option<&'a str>,
    conditions: Conditions,
}

pub(super) fn scan(
    out: &mut Evidence<'_, '_>,
    id: Option<&str>,
    document: &Value,
) -> Result<(), InspectError> {
    let (data, pointer, conditions) = conditional_document(document);
    let recipe_type = data["type"].as_str();
    let recipe = Recipe {
        id,
        recipe_type,
        conditions,
    };
    // In the recipe codec an unqualified serializer name selects Minecraft.
    // This convenience does not apply to the resource IDs reported as evidence.
    let vanilla = recipe_type.and_then(|kind| match kind.split_once(':') {
        None => Some(kind),
        Some(("minecraft", name)) => Some(name),
        _ => None,
    });
    match vanilla {
        Some("crafting_shaped") => {
            let key_pointer = child(pointer, "key");
            if let Some(keys) = data["key"].as_object() {
                for (symbol, ingredient) in keys {
                    out.check()?;
                    recipe.ingredient(out, &child(&key_pointer, symbol), ingredient)?;
                }
            } else if out.query_relevant(&[id, recipe_type]) {
                out.unresolved("malformed_recipe_input", Some("item"));
            }
        }
        Some("crafting_shapeless") => {
            let ingredients = child(pointer, "ingredients");
            if let Some(values) = data["ingredients"].as_array() {
                for (index, ingredient) in values.iter().enumerate() {
                    out.check()?;
                    recipe.ingredient(out, &element(&ingredients, index), ingredient)?;
                }
            } else if out.query_relevant(&[id, recipe_type]) {
                out.unresolved("malformed_recipe_input", Some("item"));
            }
        }
        Some("smelting" | "blasting" | "smoking" | "campfire_cooking" | "stonecutting") => {
            recipe.ingredient(out, &child(pointer, "ingredient"), &data["ingredient"])?;
        }
        Some("smithing_transform" | "smithing_trim") => {
            for key in ["template", "base", "addition"] {
                recipe.ingredient(out, &child(pointer, key), &data[key])?;
            }
        }
        _ => return recipe.opaque(out, pointer, data, None, "unsupported_recipe_type", None),
    }

    if vanilla == Some("smithing_trim") {
        if out.query_relevant(&[id, recipe_type]) {
            out.unresolved("dynamic_recipe_output", Some("item"));
        }
        return recipe.reference(out, pointer, data, None);
    }
    let result = &data["result"];
    let pointer = child(pointer, "result");
    let raw = result["id"].as_str();
    let Some(resource_id) = raw.and_then(explicit_id) else {
        return recipe.opaque(
            out,
            &pointer,
            result,
            raw,
            "unresolved_recipe_output",
            Some("item"),
        );
    };
    let mut details = recipe.details();
    details["count"] = json!(result["count"].as_u64());
    out.emit(
        "recipe_output",
        Some("item"),
        Some(resource_id),
        &pointer,
        result,
        details,
        &[recipe.id, recipe.recipe_type],
    )
}

impl Recipe<'_> {
    fn details(&self) -> Value {
        let recipe_type = self.recipe_type.map(|name| clip(name).0);
        let mut details = json!({"recipe_id": self.id, "recipe_type": recipe_type});
        self.conditions.attach(&mut details);
        details
    }

    fn ingredient(
        &self,
        out: &mut Evidence<'_, '_>,
        pointer: &str,
        value: &Value,
    ) -> Result<(), InspectError> {
        out.check()?;
        if !out.traversable(pointer, Some("item")) {
            return Ok(());
        }
        if let Some(alternatives) = value.as_array() {
            // An empty ingredient list has no declared concrete item.
            for (index, ingredient) in alternatives.iter().enumerate() {
                self.ingredient(out, &element(pointer, index), ingredient)?;
            }
            return Ok(());
        }
        let (raw, is_tag) = match (
            value["item"].as_str(),
            value["tag"].as_str(),
            value.get("type"),
        ) {
            (Some(item), None, None) => (Some(item), false),
            (None, Some(tag), None) => (Some(tag), true),
            _ => (None, false),
        };
        let Some(id) = raw.and_then(explicit_id) else {
            return self.opaque(
                out,
                pointer,
                value,
                raw,
                "unresolved_recipe_input",
                Some("item"),
            );
        };
        let (id, tag_id) = if is_tag {
            (None, Some(id))
        } else {
            (Some(id), None)
        };
        let mut details = self.details();
        details["tag_id"] = json!(tag_id);
        out.emit(
            "recipe_input",
            Some("item"),
            id,
            pointer,
            value,
            details,
            &[self.id, self.recipe_type, tag_id],
        )
    }

    fn reference(
        &self,
        out: &mut Evidence<'_, '_>,
        pointer: &str,
        value: &Value,
        reference: Option<&str>,
    ) -> Result<(), InspectError> {
        let mut details = self.details();
        details["reference_id"] = json!(reference.map(|name| clip(name).0));
        out.emit(
            "reference",
            None,
            None,
            pointer,
            value,
            details,
            &[self.id, self.recipe_type, reference],
        )
    }

    fn opaque(
        &self,
        out: &mut Evidence<'_, '_>,
        pointer: &str,
        value: &Value,
        raw: Option<&str>,
        code: &'static str,
        kind: Option<&str>,
    ) -> Result<(), InspectError> {
        let nested_match = self.references(out, pointer, value)?;
        if nested_match || out.query_relevant(&[self.id, self.recipe_type, raw]) {
            out.unresolved(code, kind);
        }
        if !value.is_string() || !nested_match {
            self.reference(out, pointer, value, raw)?;
        }
        Ok(())
    }

    fn references(
        &self,
        out: &mut Evidence<'_, '_>,
        pointer: &str,
        value: &Value,
    ) -> Result<bool, InspectError> {
        out.check()?;
        if !out.traversable(pointer, None) {
            return Ok(false);
        }
        let mut matched = false;
        match value {
            Value::String(text)
                if explicit_id(text.strip_prefix('#').unwrap_or(text)).is_some() =>
            {
                self.reference(out, pointer, value, Some(text))?;
                matched = out.query_relevant(&[Some(text)]);
            }
            Value::Array(values) => {
                for (index, value) in values.iter().enumerate() {
                    matched |= self.references(out, &element(pointer, index), value)?;
                }
            }
            Value::Object(object) => {
                for (key, value) in object {
                    if !matches!(key.as_str(), "type" | CONDITIONS_KEY) {
                        matched |= self.references(out, &child(pointer, key), value)?;
                    }
                }
            }
            _ => {}
        }
        Ok(matched)
    }
}
