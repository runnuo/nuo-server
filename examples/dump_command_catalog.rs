//! Generate the client fixture from the server's command catalog.
//! Run with an empty NUO_HOME to exclude machine-local agent definitions.
fn main() -> Result<(), serde_json::Error> {
    let catalog = nuo_server::composition::startup::command_catalog(&[]);
    println!("{}", serde_json::to_string_pretty(&catalog)?);
    Ok(())
}
