use super::cookies::CookieJar;
use super::data_api::{ApiError, DataApi, OAuthSession};
use super::innertube::MusicApi;
use super::model::*;
use super::secrets::StoredSession;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Clone, Default)]
pub enum Session {
    #[default]
    Guest,
    SignedIn(Arc<Account>),
}

pub struct Account {
    pub name: String,
    access: Access,
    cancelled: Arc<AtomicBool>,
    /// Tells this sign-in from any other, before or after it.
    serial: u64,
}

fn next_serial() -> u64 {
    static SERIAL: AtomicU64 = AtomicU64::new(1);
    SERIAL.fetch_add(1, Ordering::Relaxed)
}

enum Access {
    OAuth(OAuthSession),
    Cookies(Arc<CookieJar>),
}

impl Session {
    #[cfg(test)]
    pub(crate) fn fixture_cookies(name: &str) -> Self {
        Self::SignedIn(Arc::new(Account {
            name: name.into(),
            access: Access::Cookies(Arc::new(CookieJar::fixture())),
            cancelled: Arc::new(AtomicBool::new(false)),
            serial: next_serial(),
        }))
    }

    /// The name a resolved track is kept under: links got with one account are never used by
    /// another one or by a guest.
    pub fn cache_key(&self, id: &str) -> String {
        match self.account() {
            Some(account) => format!("{}/{id}", account.serial),
            None => id.to_owned(),
        }
    }

    pub fn verify(
        agent: &ureq::Agent,
        stored: StoredSession,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Self, &'static str> {
        let (access, name) = match stored {
            StoredSession::OAuth {
                credentials,
                tokens,
            } => {
                let oauth = OAuthSession::new(credentials, tokens);
                let api = DataApi::new(agent, &oauth, &cancelled);
                let name = api.account().map_err(|_| "YouTube Data API не подтвердил канал. Проверь доступ приложения и разрешения")?;
                api.page(&BrowseTarget::Library, None)
                    .map_err(|_| "YouTube Data API не дал прочитать плейлисты канала")?;
                (Access::OAuth(oauth), name)
            }
            StoredSession::Cookies(jar) => {
                let name = MusicApi::new(agent, Some(&jar), &cancelled)
                    .account()
                    .map_err(
                        |_| "YouTube Music не подтвердил аккаунт. Проверь cookies и номер аккаунта",
                    )?;
                (Access::Cookies(Arc::new(jar)), name)
            }
        };
        Ok(Self::SignedIn(Arc::new(Account {
            name,
            access,
            cancelled,
            serial: next_serial(),
        })))
    }

    pub fn stored(&self) -> Option<StoredSession> {
        Some(match &self.account()?.access {
            Access::OAuth(oauth) => StoredSession::OAuth {
                credentials: oauth.credentials.clone(),
                tokens: oauth.tokens(),
            },
            Access::Cookies(jar) => StoredSession::Cookies(jar.as_ref().clone()),
        })
    }

    fn account(&self) -> Option<&Account> {
        match self {
            Self::Guest => None,
            Self::SignedIn(account) => Some(account),
        }
    }

    pub fn label(&self) -> String {
        let Some(account) = self.account() else {
            return "Гость".into();
        };
        let label = match &account.access {
            Access::OAuth(oauth) if oauth.writable() => "YouTube OAuth · чтение и запись",
            Access::OAuth(_) => "YouTube OAuth · чтение",
            Access::Cookies(_) => "YouTube Music Cookies · библиотека, запись, Моя волна",
        };
        format!("{label} · {}", account.name)
    }

    pub fn take_secret_update(&self) -> bool {
        self.account().is_some_and(
            |account| matches!(&account.access, Access::OAuth(oauth) if oauth.take_changed()),
        )
    }

    pub fn writable(&self) -> bool {
        self.account().is_some_and(|account| match &account.access {
            Access::OAuth(oauth) => oauth.writable(),
            Access::Cookies(_) => true,
        })
    }

    pub fn cookies(&self) -> Option<Arc<CookieJar>> {
        let Access::Cookies(jar) = &self.account()?.access else {
            return None;
        };
        Some(jar.clone())
    }

    pub fn active(&self) -> bool {
        self.account()
            .is_none_or(|account| !account.cancelled.load(Ordering::Acquire))
    }

    pub fn cancel(&self) {
        if let Some(account) = self.account() {
            account.cancelled.store(true, Ordering::Release);
        }
    }

    pub fn page(
        &self,
        agent: &ureq::Agent,
        target: &BrowseTarget,
        token: Option<&Continuation>,
    ) -> Result<YtmPage, YtmShelfStatus> {
        static GUEST: AtomicBool = AtomicBool::new(false);
        let Some(account) = self.account() else {
            return MusicApi::new(agent, None, &GUEST).page(target, token);
        };
        if !self.active() {
            return Err(ApiError::Cancelled.status());
        }
        match &account.access {
            Access::OAuth(oauth) if target.needs_account() => {
                DataApi::new(agent, oauth, &account.cancelled)
                    .page(target, token)
                    .map_err(ApiError::status)
            }
            Access::OAuth(_) => MusicApi::new(agent, None, &account.cancelled).page(target, token),
            Access::Cookies(jar) => {
                MusicApi::new(agent, Some(jar), &account.cancelled).page(target, token)
            }
        }
    }

    fn mutate(&self, agent: &ureq::Agent, action: &Mutation) -> Result<(), ApiError> {
        let account = self.account().ok_or(ApiError::Denied)?;
        match &account.access {
            Access::OAuth(oauth) => DataApi::new(agent, oauth, &account.cancelled).mutate(action),
            Access::Cookies(jar) => {
                MusicApi::new(agent, Some(jar), &account.cancelled).mutate(action)
            }
        }
    }

    fn visit_collection(
        &self,
        agent: &ureq::Agent,
        target: &BrowseTarget,
        mut visit: impl FnMut(YtmItem),
    ) -> Result<(), YtmShelfStatus> {
        let mut token: Option<Continuation> = None;
        let mut seen = HashSet::new();
        for _ in 0..100 {
            let page = match self.page(agent, target, token.as_ref()) {
                Ok(page) => page,
                Err(YtmShelfStatus::Empty) if token.is_none() => return Ok(()),
                Err(status) => return Err(status),
            };
            let mut next = None;
            for shelf in page.shelves {
                next = next.or(shelf.continuation);
                for item in shelf.items {
                    visit(item);
                }
            }
            let Some(next) = next else {
                return Ok(());
            };
            if !seen.insert(next.0.clone()) {
                break;
            }
            token = Some(next);
        }
        Err(YtmShelfStatus::Failed(
            "Не удалось прочитать все страницы коллекции".into(),
        ))
    }

    pub fn playlists(
        &self,
        agent: &ureq::Agent,
    ) -> Result<Vec<(String, BrowseTarget)>, YtmShelfStatus> {
        let mut lists = Vec::new();
        self.visit_collection(agent, &BrowseTarget::Library, |item| {
            if let YtmItem::Collection {
                title,
                target,
                editable: true,
                ..
            } = item
                && !lists.iter().any(|(_, existing)| existing == &target)
            {
                lists.push((title, target));
            }
        })?;
        Ok(lists)
    }

    fn snapshot(
        &self,
        agent: &ureq::Agent,
        action: &Mutation,
    ) -> Result<HashSet<String>, YtmShelfStatus> {
        match action {
            Mutation::Create(title) => Ok(self
                .playlists(agent)?
                .into_iter()
                .filter_map(|(name, target)| {
                    if &name != title {
                        return None;
                    }
                    match target {
                        BrowseTarget::Playlist(id) | BrowseTarget::DataPlaylist(id) => Some(id),
                        _ => None,
                    }
                })
                .collect()),
            Mutation::Add { playlist, video_id } => {
                let mut entries = HashSet::new();
                self.visit_collection(agent, playlist, |item| {
                    if let YtmItem::Track {
                        video_id: id,
                        occurrence: Some(occurrence),
                        ..
                    } = item
                        && &id == video_id
                    {
                        let (Occurrence::Music(key) | Occurrence::Data(key)) = occurrence;
                        entries.insert(key);
                    }
                })?;
                Ok(entries)
            }
            _ => Ok(HashSet::new()),
        }
    }

    pub fn edit(
        &self,
        agent: &ureq::Agent,
        action: &Mutation,
        previous: Option<HashSet<String>>,
    ) -> EditResult {
        edit_once(
            action,
            previous,
            || self.snapshot(agent, action),
            || self.mutate(agent, action),
        )
    }
}

fn edit_once(
    action: &Mutation,
    previous: Option<HashSet<String>>,
    mut snapshot: impl FnMut() -> Result<HashSet<String>, YtmShelfStatus>,
    mutate: impl FnOnce() -> Result<(), ApiError>,
) -> EditResult {
    let needs_check = matches!(action, Mutation::Create(_) | Mutation::Add { .. });
    let before = if needs_check {
        match snapshot() {
            Ok(before) => before,
            Err(status) => {
                return previous.map_or_else(|| EditResult::Failed(status), EditResult::Uncertain);
            }
        }
    } else {
        HashSet::new()
    };
    if let Some(previous) = previous {
        return if before.difference(&previous).next().is_some() {
            EditResult::Confirmed
        } else {
            // A late server commit can still show up after a successful read.
            EditResult::Uncertain(previous)
        };
    }
    match mutate() {
        Ok(()) => EditResult::Confirmed,
        Err(ApiError::Uncertain | ApiError::Invalid) if needs_check => {
            if snapshot().is_ok_and(|after| after.difference(&before).next().is_some()) {
                EditResult::Confirmed
            } else {
                EditResult::Uncertain(before)
            }
        }
        Err(ApiError::Denied) => EditResult::Failed(YtmShelfStatus::Failed(
            "YouTube отклонил изменение. Проверь права на коллекцию".into(),
        )),
        Err(error) => EditResult::Failed(error.status()),
    }
}

pub enum EditResult {
    Confirmed,
    Uncertain(HashSet<String>),
    Failed(YtmShelfStatus),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn ambiguous_create_or_add_only_reads_on_repeat_until_the_new_id_appears() {
        for action in [
            Mutation::Create("Fixture".into()),
            Mutation::Add {
                playlist: BrowseTarget::Playlist("PLanon".into()),
                video_id: "SampleID001".into(),
            },
        ] {
            let existing = HashSet::from(["old".to_owned()]);
            let visible = HashSet::from(["old".to_owned(), "new".to_owned()]);
            let mut reads = VecDeque::from([Ok(existing.clone()), Ok(existing), Ok(visible)]);
            let mut snapshot = || reads.pop_front().unwrap();
            let first = edit_once(&action, None, &mut snapshot, || Err(ApiError::Uncertain));
            let EditResult::Uncertain(previous) = first else {
                panic!("uncertain response must retain baseline");
            };
            let second = edit_once(&action, Some(previous), &mut snapshot, || {
                panic!("duplicate write")
            });
            assert!(matches!(second, EditResult::Confirmed));
            assert!(reads.is_empty());
        }
    }
}
