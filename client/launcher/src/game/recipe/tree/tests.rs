use super::*;

fn layer(tree: &mut Tree, query: &Query, depth: usize, reply: Value) -> Result<()> {
    let ids = tree.missing();
    if !ids.is_empty() {
        tree.catalog
            .apply(&ids, serde_json::from_value(reply)?, query.use_inventory)?;
    }
    tree.expand_layer(depth, query)
}

#[test]
fn shaped_recipes_are_batched_and_stock_is_counted_once() {
    let query = Query::parse(&json!({"outputItemId":"stick","outputCount":5})).unwrap();
    let mut tree = Tree::new(&query);
    layer(&mut tree, &query, 0, json!({
        "revision":"a",
        "inventory":[{"itemId":"oak_planks","count":1}],
        "recipes":[{
            "recipeId":"sticks","type":"crafting_shaped",
            "outputs":[{"itemId":"stick","count":4}],
            "shape":{"pattern":["A","A"],"key":{"A":{"tags":[{"tagId":"planks","examples":[{"itemId":"birch_planks"},{"itemId":"oak_planks"}]}]}}}
        }]
    })).unwrap();
    assert_eq!(tree.missing(), ["oak_planks"]);
    layer(
        &mut tree,
        &query,
        1,
        json!({
            "revision":"a",
            "inventory":[{"itemId":"oak_planks","count":99}],
            "recipes":[{
                "recipeId":"planks","type":"crafting_shapeless",
                "outputs":[{"itemId":"oak_planks","count":4}],
                "inputs":[{"items":[{"itemId":"oak_log"}]}, {"items":[{"itemId":"resin"}]}]
            }]
        }),
    )
    .unwrap();
    assert_eq!(tree.missing(), ["oak_log", "resin"]);
    layer(&mut tree, &query, 2, json!({"revision":"a","recipes":[]})).unwrap();
    let text = tree.render().unwrap();
    assert!(text.contains("materials 1x oak_log + 1x resin"), "{text}");
    assert!(text.contains("N1 4x oak_planks (inventory=1)"), "{text}");
    assert!(
        text.contains("leftovers 1x oak_planks + 3x stick"),
        "{text}"
    );
    assert!(text.contains("recipe=sticks,batches=2,shape=A|A"), "{text}");
}

#[test]
fn rejects_mixed_revisions_and_stops_cycles() {
    let query = Query::parse(&json!({"outputItemId":"a","useInventory":false})).unwrap();
    let mut tree = Tree::new(&query);
    let response = |revision: &str, item: &str, ingredient: &str| {
        json!({
            "revision":revision,
            "recipes":[{
                "recipeId":item,"type":"crafting_shapeless",
                "outputs":[{"itemId":item}],
                "inputs":[{"items":[{"itemId":ingredient}]}]
            }]
        })
    };
    layer(&mut tree, &query, 0, response("1", "a", "b")).unwrap();
    assert!(layer(&mut tree, &query, 1, response("2", "b", "a")).is_err());
    layer(&mut tree, &query, 1, response("1", "b", "a")).unwrap();
    assert!(tree.missing().is_empty());
    layer(&mut tree, &query, 2, Value::Null).unwrap();
    assert!(tree.frontier.is_empty());
    assert!(
        tree.render()
            .unwrap()
            .contains("unresolved 1x a reason=cycle")
    );
}

#[test]
fn selected_recipe_handles_fluids_and_remainders() {
    let query = Query::parse(&json!({
        "outputItemId":"cake","outputCount":2,"recipeId":"b","ingredientItemId":"milk",
        "useInventory":false,"includeAlternatives":true
    }))
    .unwrap();
    let mut tree = Tree::new(&query);
    layer(&mut tree, &query, 0, json!({
        "revision":"a",
        "recipes":[
            {"recipeId":"a","type":"cake","outputs":[{"itemId":"cake"}]},
            {"recipeId":"b","type":"cake","outputs":[{"itemId":"cake"}],"inputs":[
                {"items":[{"itemId":"cream"},{"itemId":"milk","count":2,"remainder":{"itemId":"bucket"}}]},
                {"fluids":[{"fluidId":"water","amount":250}]}
            ]}
        ]
    })).unwrap();
    assert_eq!(tree.missing(), ["milk"]);
    layer(&mut tree, &query, 1, json!({"revision":"a","recipes":[]})).unwrap();
    let text = tree.render().unwrap();
    assert!(text.contains("materials 4x milk + 500mb water"), "{text}");
    assert!(text.contains("leftovers 4x bucket"), "{text}");
    assert!(text.contains("alternatives cake recipes=a"), "{text}");
}

#[test]
fn depth_and_amount_limits_are_explicit() {
    let query =
        Query::parse(&json!({"outputItemId":"a","maxDepth":0,"useInventory":false})).unwrap();
    let mut tree = Tree::new(&query);
    layer(
        &mut tree,
        &query,
        0,
        json!({
            "revision":"a",
            "recipes":[{"recipeId":"a","type":"crafting_shapeless","outputs":[{"itemId":"a"}]}]
        }),
    )
    .unwrap();
    assert!(tree.render().unwrap().contains("reason=max_depth"));
    assert!(Query::parse(&json!({"outputItemId":"a","maxDepth":33})).is_err());
    assert!(Query::parse(&json!({"outputItemId":"a","outputCount":0})).is_err());
    assert!(multiply(u64::MAX, 2).is_err());
}
