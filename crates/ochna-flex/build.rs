// `sqlx::migrate!` embeds the migration files at compile time; without this,
// cargo does not notice a new migration file and keeps the old embedded set.
fn main() {
    println!("cargo:rerun-if-changed=migrations");
}
