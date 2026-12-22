//! GitHub, Linear or an MCP server starting to need a sign-in: from what is kept of each, not from a
//! connector's sync status, which goes back and forth as it retries.

use ar_data::{Entity as _, Refused, Touched, Tx};
use ar_store::automation_events::{Event, INTEGRATION_SIGN_IN, quoted};
use ar_store::automation_pending::{awaited, raise};
use ar_store::mcp::{McpServer, McpState};

use crate::connection::Connection;
use crate::data::invalid;

/// Raises an event for each connection and server among `touched` that now needs a sign-in and didn't, if any
/// automation waits for one.
pub(super) fn observe(tx: &mut Tx<'_>, touched: &[Touched]) -> Result<(), Refused> {
    let mut touched =
        touched.iter().filter(|touched| [Connection::KIND, McpState::KIND].contains(&touched.kind)).peekable();
    if touched.peek().is_none() || !awaited(&tx.read(), &[INTEGRATION_SIGN_IN]).map_err(invalid)? {
        return Ok(());
    }
    let mut happened = Vec::new();
    for touched in touched {
        if touched.kind == Connection::KIND {
            let needs =
                |connection: &Connection| connection.on && (connection.signed_out || connection.token_error.is_some());
            let Some(after) = tx.read().get::<Connection>(&touched.id).map_err(invalid)? else { continue };
            if needs(&after) && !touched.before::<Connection>().map_err(invalid)?.is_some_and(|before| needs(&before)) {
                let name = after.host.label();
                happened.push(Event {
                    host: Some(after.host.key().into()),
                    title: Some(name.into()),
                    ..event(&after.id, tx.now(), format!("{name} needs the user to sign in again."))
                });
            }
        } else {
            let Some(after) = tx.read().get::<McpState>(&touched.id).map_err(invalid)? else { continue };
            let needed = touched.before::<McpState>().map_err(invalid)?.is_some_and(|before| before.needs_sign_in);
            if !after.needs_sign_in || needed {
                continue;
            }
            let Some(server) = tx.read().get::<McpServer>(&after.server).map_err(invalid)? else { continue };
            let text = format!("The MCP server {} needs the user to sign in.", quoted(&server.name));
            happened.push(Event { title: Some(server.name), ..event(&format!("mcp:{}", server.id), tx.now(), text) });
        }
    }
    raise(tx, &happened, tx.now())
}

fn event(integration: &str, at: i64, text: String) -> Event {
    Event {
        event: INTEGRATION_SIGN_IN.into(),
        item: format!("integration:{integration}"),
        at,
        text,
        ..Event::default()
    }
}
