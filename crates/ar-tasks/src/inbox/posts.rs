//! What's news about what a bot, or a chat's agent, wrote to the operator: that it did, and each answer in the
//! conversation under it. The operator's own reply marks it read, and so does that a request is over.

use ar_data::{Entity as _, Refused, Touched, Tx};

use super::{News, Place, Subject, What, seen, tell};
use crate::Actor;
use crate::bot_posts::BotPost;
use crate::data::invalid;

pub(super) fn observe(tx: &mut Tx<'_>, touched: &[Touched]) -> Result<(), Refused> {
    for touched in touched.iter().filter(|touched| touched.kind == BotPost::KIND) {
        let Some(post) = tx.read().get::<BotPost>(&touched.id).map_err(invalid)? else { continue };
        let subject = Subject::Post(post.id);
        let news = |what, excerpt: &str, place, at| News {
            subject: subject.clone(),
            what,
            by: Some(post.author()),
            excerpt: excerpt.to_owned(),
            private: false,
            place,
            at,
        };
        let Some(before) = touched.before::<BotPost>().map_err(invalid)? else {
            tell(tx, news(What::Posted { kind: post.kind }, &post.text, None, post.at))?;
            continue;
        };
        if post.over.is_some() && before.over.is_none() {
            seen(tx, &subject, tx.now())?;
        }
        for reply in &post.replies[before.replies.len().min(post.replies.len())..] {
            match reply.by {
                Actor::Operator => seen(tx, &subject, reply.at)?,
                _ => tell(tx, news(What::Replied, &reply.text, Some(Place::Reply(reply.n)), reply.at))?,
            }
        }
    }
    Ok(())
}
