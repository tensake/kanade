use crate::catalog::{Catalog, secondary};

use super::*;

pub(super) async fn lookup(
    link: secondary::Link,
    query: Option<&str>,
    watch: bool,
) -> Result<secondary::Matches, String> {
    use std::time::Duration;
    use tokio::sync::Semaphore;

    static LOOKUPS: Semaphore = Semaphore::const_new(2);
    let _permit = LOOKUPS
        .try_acquire()
        .map_err(|_| "Other link lookups are in progress. Try again shortly.".to_owned())?;
    match tokio::time::timeout(Duration::from_secs(30), async {
        Catalog::new()?.secondary_matches(link, query, watch).await
    })
    .await
    {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(_) => Err("The link lookup timed out. Try again.".into()),
    }
}

pub(super) fn picker<V: IntoView + 'static>(
    matches: secondary::Matches,
    action: &'static str,
    submit: &'static str,
    fields: impl Fn() -> V + Send + 'static,
) -> impl IntoView {
    let fallback_label = matches.fallback_label;
    let title = if matches.title.is_empty() {
        format!("Find a YouTube Music {}", matches.kind)
    } else {
        format!("YouTube Music matches for {}", matches.title)
    };
    let query_missing = matches.query.is_empty();
    let search_failed = matches.search_failed;
    let empty = matches.candidates.is_empty();
    let link_titles = matches.kind != "song";
    let options = matches.candidates.into_iter().enumerate().map(|(index, candidate)| {
        let id = format!("music-match-{index}");
        let title_id = format!("{id}-title");
        view! {
            <div class="match-option">
                <label for=id.clone() class="match-choice">
                    <input id=id.clone() type="radio" name="match_url" value=candidate.url.clone()
                        aria-labelledby=title_id.clone() required />
                    {candidate.artwork.map(|url| view! {
                        <img src=url alt="" width="40" height="40" loading="lazy" referrerpolicy="no-referrer" />
                    })}
                </label>
                <span>
                    {if link_titles {
                        view! { <a class="match-title" id=title_id href=candidate.url target="_blank" rel="noopener">{candidate.title}</a> }.into_any()
                    } else {
                        view! { <label class="match-title" id=title_id for=format!("music-match-{index}")>{candidate.title}</label> }.into_any()
                    }}
                    <small>{candidate.detail}</small>
                </span>
            </div>
        }
    }).collect_view();
    view! {
        <Section title=title class="match-picker">
            {empty.then(|| view! {
                <Notice tone=Tone::Info>{if search_failed {
                    "YouTube Music search is unavailable. Try again or use the source catalog."
                } else if query_missing {
                    "The link did not provide a title. Search by name on YouTube Music."
                } else {
                    "No matches found. Try a different search."
                }}</Notice>
            })}
            <form method="post" action=action class="direct-lookup">
                {fields()}
                <Field label=format!("Search YouTube Music for this {}", matches.kind)>
                    <input class="ak-input" name="query" type="search" maxlength="250" value=matches.query required />
                </Field>
                <Button kind=ButtonType::Submit variant=ButtonVariant::Outline>"Search"</Button>
            </form>
            {(!empty).then(|| view! {
                <form method="post" action=action class="ak-stack">
                    {fields()}
                    <fieldset class="match-options" data-nav-focus="" tabindex="-1">
                        <legend>{format!("Select a {}", matches.kind)}</legend>
                        <div class="match-option-list">{options}</div>
                    </fieldset>
                    <div class="ak-cluster">
                        <Button kind=ButtonType::Submit>{submit}</Button>
                    </div>
                </form>
            })}
            <form method="post" action=action class="match-fallback">
                {fields()}
                <input type="hidden" name="fallback" value="1" />
                <Button kind=ButtonType::Submit variant=ButtonVariant::Outline>{fallback_label}</Button>
            </form>
        </Section>
    }
}
