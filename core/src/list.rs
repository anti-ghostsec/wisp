//! The History page's list, in the look of the Bookmarks and Passwords pages:
//! a card of rows for each day, with a letter in place of a site's icon
//! (fetching icons would tell sites what's kept).

/// The page's style.
pub const STYLE: &str = include_str!("list.css");

/// A visit as shown: its day and time in words, empty where not known.
pub struct Row<'a> {
    pub url: &'a str,
    pub title: &'a str,
    pub day: String,
    pub time: String,
}

fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

/// A site's letter and its colour (a hue, 0 to 359): the same ones the
/// Bookmarks and Passwords pages give it.
fn tile(url: &str) -> (char, u32) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("").to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let hue = host.chars().fold(0, |h, c| (h * 31 + c as u32) % 360);
    (host.chars().next().and_then(|c| c.to_uppercase().next()).unwrap_or('?'), hue)
}

/// The rows as HTML, a card for each day.
pub fn days<'a>(rows: impl Iterator<Item = Row<'a>>) -> String {
    let mut html = String::new();
    let mut day: Option<String> = None;
    for r in rows {
        if day.as_ref() != Some(&r.day) {
            if day.is_some() {
                html.push_str("</ol></section>");
            }
            html.push_str("<section>");
            if !r.day.is_empty() {
                html.push_str(&format!("<h2>{}</h2>", escape(&r.day)));
            }
            html.push_str("<ol>");
        }
        let (letter, hue) = tile(r.url);
        let url = escape(r.url);
        let title = escape(if r.title.is_empty() { r.url } else { r.title });
        html.push_str(&format!(
            "<li><a href=\"{url}\"><span class=tile style=\"--hue:{hue}\" aria-hidden=true>{}</span><span class=what><span class=name>{title}</span><small>{url}</small></span><time>{}</time></a></li>",
            escape(&letter.to_string()),
            escape(&r.time),
        ));
        day = Some(r.day);
    }
    if day.is_some() {
        html.push_str("</ol></section>");
    }
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row<'a>(url: &'a str, title: &'a str, day: &str) -> Row<'a> {
        Row { url, title, day: day.into(), time: "09:30".into() }
    }

    #[test]
    fn a_card_for_each_day() {
        let html = days([row("https://a.example/", "A", "Today"), row("https://b.example/", "", "Today"), row("https://a.example/", "A", "Yesterday")].into_iter());
        assert_eq!(html.matches("<section>").count(), 2);
        assert_eq!(html.matches("</ol></section>").count(), 2);
        assert_eq!(html.matches("<li>").count(), 3);
        assert!(html.contains("<span class=name>https://b.example/</span>"));
        assert_eq!(days(std::iter::empty()), "");
    }

    #[test]
    fn what_a_site_calls_itself_stays_text() {
        let html = days([row("https://a.example/?q=\"><script>x</script>", "<img src=x onerror='y'>", "Today")].into_iter());
        assert!(!html.contains("<script") && !html.contains("<img") && !html.contains("'y'"));
        assert!(!html.contains("q=\""));
    }

    #[test]
    fn letters_are_the_sites() {
        assert_eq!(tile("https://www.example.org/x").0, 'E');
        assert_eq!(tile("https://www.example.org/x"), tile("http://user@EXAMPLE.org:8080?y"));
        assert_eq!(tile("").0, '?');
    }
}
