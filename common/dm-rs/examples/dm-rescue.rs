//! cargo run --features client --example dm-rescue -- GAME ORIGIN ACCOUNT HOST [NAME EXPORT_PARENT [--remove-after-export]]
#[cfg(feature = "client")]
fn main() -> anyhow::Result<()> {
    use rdi_dm::client::{
        cache::{CachePaths, WorldPool},
        session::rescue,
    };
    let args: Vec<_> = std::env::args().collect();
    anyhow::ensure!(
        matches!(args.len(), 5 | 7) || (args.len() == 8 && args[7] == "--remove-after-export"),
        "GAME ORIGIN ACCOUNT HOST [NAME EXPORT_PARENT [--remove-after-export]]"
    );
    let pool = WorldPool::open(
        CachePaths::new(
            args[1].as_ref(),
            &args[2],
            args[3].parse()?,
            args[4].parse()?,
        )?,
        || false,
    )?;
    if args.len() == 5 {
        for item in rescue::list(&pool)? {
            println!(
                "{} {:.2} MiB {}天 待补传={} 重复副本={:?}",
                item.name,
                item.bytes as f64 / 1048576.,
                item.age_days,
                item.pending,
                item.duplicate_of
            );
        }
    } else {
        println!(
            "{}",
            rescue::export(&pool, &args[5], args[6].as_ref(), args.len() == 8)?.display()
        );
    }
    Ok(())
}
#[cfg(not(feature = "client"))]
fn main() {
    eprintln!("enable --features client")
}
