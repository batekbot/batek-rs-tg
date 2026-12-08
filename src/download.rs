//! Скачивание видео по ссылке из Telegram.
//!
//! Поддерживаются TikTok, YouTube, Instagram (reels/post/tv) и X/Twitter.
//! Загрузка идёт через `yt-dlp`: это та же внешняя зависимость, что и у
//! кэша YouTube. Бот не тянет отдельный HTTP-клиент и не разбирает страницы
//! сам: yt-dlp уже знает про форматы, подписи и редиректы этих площадок.
//!
//! Ограничения: только http/https, только разрешённые хосты, один файл,
//! без плейлиста, таймаут на процесс, размер после скачивания проверяется
//! до отправки в Telegram.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
use tokio::process::Command;
use tracing::warn;

use crate::youtube::ytdlp_env;

/// Таймаут на скачивание одного видео. Короткие ролики обычно укладываются
/// за секунды, но сеть и площадка могут тупить; без таймаута процесс висит
/// до перезапуска бота.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);

/// Префикс имени временного каталога. Каталог удаляется после отправки,
/// даже если отправка не удалась.
const TMP_PREFIX: &str = "batek-dl";

/// Результат скачивания: путь к файлу и каталог, который нужно удалить.
#[derive(Debug)]
pub struct DownloadedVideo {
    pub path: PathBuf,
    dir: PathBuf,
}

impl DownloadedVideo {
    /// Удаляет временный каталог со всем содержимым. Ошибка удаления не
    /// должна ломать ответ пользователю: файл уже отправлен или отправка
    /// уже провалилась.
    pub async fn cleanup(self) {
        if let Err(e) = tokio::fs::remove_dir_all(&self.dir).await {
            warn!("скачивание: не удалось удалить {}: {e}", self.dir.display());
        }
    }
}

/// Проверяет, что текст сообщения это поддерживаемая ссылка и ничего кроме.
/// Пробелы по краям допускаются, переносы строк внутри ссылки нет.
pub fn extract_supported_url(text: &str) -> Option<&str> {
    let candidate = text.trim();
    if candidate.is_empty() {
        return None;
    }
    if candidate.chars().any(char::is_whitespace) {
        return None;
    }
    if is_supported_url(candidate) {
        Some(candidate)
    } else {
        None
    }
}

/// Поддерживаемая ссылка на видео-платформу.
pub fn is_supported_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !matches!(scheme, "http" | "https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host
        .split(':')
        .next()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }

    if is_tiktok_host(&host) {
        return is_tiktok_video_path(rest);
    }
    if is_youtube_host(&host) {
        return is_youtube_video_path(rest);
    }
    if is_instagram_host(&host) {
        return is_instagram_video_path(rest);
    }
    if is_twitter_host(&host) {
        return is_twitter_video_path(rest);
    }
    if is_soundcloud_host(&host) {
        return is_soundcloud_path(rest);
    }
    false
}

fn is_tiktok_host(host: &str) -> bool {
    host == "tiktok.com"
        || host.ends_with(".tiktok.com")
        || host == "vm.tiktok.com"
        || host == "vt.tiktok.com"
}

fn is_youtube_host(host: &str) -> bool {
    host == "youtu.be" || host == "youtube.com" || host.ends_with(".youtube.com")
}

fn is_instagram_host(host: &str) -> bool {
    host == "instagram.com" || host.ends_with(".instagram.com")
}

fn is_twitter_host(host: &str) -> bool {
    host == "x.com"
        || host == "twitter.com"
        || host == "mobile.twitter.com"
        || host == "fxtwitter.com"
        || host == "vxtwitter.com"
        || host == "fixupx.com"
        || host.ends_with(".x.com")
        || host.ends_with(".twitter.com")
        || host.ends_with(".fxtwitter.com")
        || host.ends_with(".vxtwitter.com")
        || host.ends_with(".fixupx.com")
}

fn is_soundcloud_host(host: &str) -> bool {
    host == "soundcloud.com"
        || host == "m.soundcloud.com"
        || host == "on.soundcloud.com"
        || host.ends_with(".soundcloud.com")
}

fn is_tiktok_video_path(rest: &str) -> bool {
    let path = match rest.split_once('/') {
        Some((_, path)) => path,
        None => return false,
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    !path.trim_matches('/').is_empty()
}

fn is_youtube_video_path(rest: &str) -> bool {
    // rest начинается с authority; путь берём после первого '/'.
    let path = match rest.split_once('/') {
        Some((_, path)) => path,
        None => return false,
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    let path = path.trim_end_matches('/');
    let lower = path.to_ascii_lowercase();

    if lower.starts_with("shorts/") {
        return lower.len() > "shorts/".len();
    }
    if lower == "watch" {
        // Для watch нужен v=... ; без id это страница, а не видео.
        return has_query_param(rest, "v");
    }
    if lower.starts_with("live/") {
        return lower.len() > "live/".len();
    }
    // youtu.be/<id>
    let authority = rest.split('/').next().unwrap_or("").to_ascii_lowercase();
    let host = authority
        .rsplit_once('@')
        .map_or(authority.as_str(), |(_, h)| h)
        .split(':')
        .next()
        .unwrap_or("")
        .trim_end_matches('.');
    if host == "youtu.be" {
        return !path.is_empty();
    }
    false
}

fn is_instagram_video_path(rest: &str) -> bool {
    let path = match rest.split_once('/') {
        Some((_, path)) => path,
        None => return false,
    };
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_matches('/');
    let lower = path.to_ascii_lowercase();
    for prefix in ["reel/", "reels/", "p/", "tv/"] {
        if lower.starts_with(prefix) && lower.len() > prefix.len() {
            return true;
        }
    }
    false
}

fn is_twitter_video_path(rest: &str) -> bool {
    let path = match rest.split_once('/') {
        Some((_, path)) => path,
        None => return false,
    };
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_matches('/');
    let parts: Vec<&str> = path.split('/').collect();
    // /<user>/status/<id> или /i/status/<id>
    parts.len() >= 3 && parts[1].eq_ignore_ascii_case("status") && !parts[2].is_empty()
}

fn is_soundcloud_path(rest: &str) -> bool {
    let path = match rest.split_once('/') {
        Some((_, path)) => path,
        None => return false,
    };
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_matches('/');
    let lower = path.to_ascii_lowercase();
    !lower.is_empty()
        && !matches!(
            lower.as_str(),
            "discover" | "stream" | "upload" | "you" | "search" | "charts" | "pages" | "settings"
        )
}

fn has_query_param(rest: &str, name: &str) -> bool {
    let query = rest.split_once('?').map(|(_, q)| q).unwrap_or("");
    let query = query.split('#').next().unwrap_or("");
    query.split('&').any(|pair| {
        let key = pair.split('=').next().unwrap_or("");
        key == name && pair.len() > name.len() + 1
    })
}

/// Скачивает видео во временный каталог. Вызывающий код обязан удалить
/// каталог через `DownloadedVideo::cleanup`.
pub async fn download_video(url: &str) -> anyhow::Result<DownloadedVideo> {
    if !is_supported_url(url) {
        anyhow::bail!("ссылка не поддерживается");
    }

    let dir = make_temp_dir().await?;
    let out_tpl = dir.join("%(id)s.%(ext)s");
    let mut command = Command::new("yt-dlp");
    command
        .args([
            "--ignore-config",
            "--no-playlist",
            "--no-warnings",
            "--quiet",
            "--no-progress",
            "--socket-timeout",
            "30",
            // YouTube на части серверных IP требует подтверждение "not a bot".
            // android иногда проходит, web_safari как запасной. Для остальных
            // площадок extractor-arg не мешает.
            "--extractor-args",
            "youtube:player_client=android,web_safari",
            // Видео-площадки: предпочитаем mp4. SoundCloud/аудио: берём лучший
            // доступный аудио/контейнер, без принудительного mp4-видео.
            "-f",
            "bv*[ext=mp4]+ba[ext=m4a]/b[ext=mp4]/bv*+ba/bestaudio/best",
            "-o",
        ])
        .arg(&out_tpl)
        .arg("--print")
        .arg("after_move:filepath")
        .arg(url)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    for (key, value) in ytdlp_env() {
        command.env(key, value);
    }
    apply_cookies_arg(&mut command);
    let child = command.spawn().context("yt-dlp не запущен")?;
    let output = match tokio::time::timeout(DOWNLOAD_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => {
            let _ = tokio::fs::remove_dir_all(&dir).await;
            anyhow::bail!("yt-dlp упал: {e}");
        }
        Err(_) => {
            let _ = tokio::fs::remove_dir_all(&dir).await;
            anyhow::bail!("yt-dlp не уложился в {DOWNLOAD_TIMEOUT:?}");
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let _ = tokio::fs::remove_dir_all(&dir).await;
        anyhow::bail!("yt-dlp вернул {}: {}", output.status, last_line(&stderr));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let path = parse_downloaded_path(&stdout, &dir).await?;
    Ok(DownloadedVideo { path, dir })
}

async fn make_temp_dir() -> anyhow::Result<PathBuf> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let pid = std::process::id();
    for attempt in 0u32..20 {
        let dir = std::env::temp_dir().join(format!("{TMP_PREFIX}-{pid}-{stamp}-{attempt}"));
        match tokio::fs::create_dir(&dir).await {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).context("не удалось создать временный каталог для скачивания"),
        }
    }
    anyhow::bail!("не удалось подобрать имя временного каталога")
}

/// Берёт путь из stdout yt-dlp. Если stdout пустой или путь странный,
/// ищет единственный файл в каталоге: так скачивание не ломается из-за
/// лишней строки в выводе.
async fn parse_downloaded_path(stdout: &str, dir: &Path) -> anyhow::Result<PathBuf> {
    for line in stdout.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let path = PathBuf::from(line);
        if path.is_file() {
            return Ok(path);
        }
        // yt-dlp иногда печатает путь относительно cwd; проверяем внутри dir.
        let in_dir = dir.join(line);
        if in_dir.is_file() {
            return Ok(in_dir);
        }
    }

    let mut entries = tokio::fs::read_dir(dir).await?;
    let mut found: Option<PathBuf> = None;
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if path.is_file() {
            if found.is_some() {
                anyhow::bail!("yt-dlp создал несколько файлов, непонятно какой отправлять");
            }
            found = Some(path);
        }
    }
    found.ok_or_else(|| anyhow::anyhow!("yt-dlp не создал файл"))
}

fn last_line(s: &str) -> &str {
    s.lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("<нет вывода>")
}

/// Опциональные cookies для yt-dlp. Нужны для площадок, которые режут
/// серверные IP (YouTube "not a bot") или требуют вход (часть Instagram).
/// Путь задаётся через YTDLP_COOKIES_FILE; файл не читается ботом и не
/// логируется, только передаётся yt-dlp.
fn apply_cookies_arg(command: &mut Command) {
    let Some(path) = std::env::var_os("YTDLP_COOKIES_FILE") else {
        return;
    };
    if path.is_empty() {
        return;
    }
    let p = PathBuf::from(&path);
    if p.is_file() {
        command.arg("--cookies").arg(p);
    } else {
        warn!("YTDLP_COOKIES_FILE задан, но файла нет: {}", p.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_supported_tiktok_links() {
        let ok = [
            "https://www.tiktok.com/@user/video/1234567890",
            "https://tiktok.com/@u/video/1",
            "https://m.tiktok.com/@u/video/1?is_copy_url=1",
            "https://vm.tiktok.com/ZMhxxxxxx/",
            "https://vt.tiktok.com/ZSxxxxxx/",
            "http://vm.tiktok.com/abc",
        ];
        for url in ok {
            assert!(is_supported_url(url), "должна поддерживаться: {url}");
            assert_eq!(extract_supported_url(url), Some(url));
        }
    }

    #[test]
    fn recognizes_supported_instagram_links() {
        let ok = [
            "https://www.instagram.com/reel/C8QkQYyNQk2/",
            "https://instagram.com/reels/C8QkQYyNQk2/",
            "https://www.instagram.com/p/C8QkQYyNQk2/",
            "https://www.instagram.com/tv/C8QkQYyNQk2/",
        ];
        for url in ok {
            assert!(is_supported_url(url), "должна поддерживаться: {url}");
        }
    }

    #[test]
    fn recognizes_supported_soundcloud_links() {
        let ok = [
            "https://soundcloud.com/artist/track",
            "https://on.soundcloud.com/AbCdE12345",
            "https://m.soundcloud.com/artist/track?in=artist/sets/name",
        ];
        for url in ok {
            assert!(is_supported_url(url), "должна поддерживаться: {url}");
        }
    }

    #[test]
    fn recognizes_supported_twitter_links() {
        let ok = [
            "https://x.com/user/status/1234567890123456789",
            "https://twitter.com/user/status/1234567890123456789",
            "https://mobile.twitter.com/user/status/1234567890123456789?s=20",
            "https://x.com/i/status/1234567890123456789",
            "https://vxtwitter.com/user/status/1234567890123456789",
            "https://fxtwitter.com/user/status/1234567890123456789",
        ];
        for url in ok {
            assert!(is_supported_url(url), "должна поддерживаться: {url}");
        }
    }

    #[test]
    fn recognizes_supported_youtube_links() {
        let ok = [
            "https://www.youtube.com/shorts/dQw4w9WgXcQ",
            "https://youtube.com/shorts/dQw4w9WgXcQ?feature=share",
            "https://m.youtube.com/shorts/dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ?t=12",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com/watch?v=dQw4w9WgXcQ&list=abc",
            "https://www.youtube.com/live/dQw4w9WgXcQ",
        ];
        for url in ok {
            assert!(is_supported_url(url), "должна поддерживаться: {url}");
        }
    }

    #[test]
    fn rejects_unsupported_or_dangerous_links() {
        let bad = [
            "",
            "not a url",
            "ftp://youtube.com/watch?v=dQw4w9WgXcQ",
            "file:///etc/passwd",
            "https://example.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com/",
            "https://youtube.com/feed/subscriptions",
            "https://youtube.com/watch?list=abc",
            "https://youtu.be/",
            "https://tiktok.com/",
            "https://www.youtube.com/shorts/",
            "https://instagram.com/",
            "https://www.instagram.com/stories/user/123/",
            "https://x.com/home",
            "https://twitter.com/user",
            "https://evil.com/https://youtube.com/watch?v=dQw4w9WgXcQ",
        ];
        for url in bad {
            assert!(!is_supported_url(url), "не должна поддерживаться: {url}");
            assert_eq!(extract_supported_url(url), None, "extract: {url}");
        }
    }

    #[test]
    fn extract_rejects_text_around_url() {
        assert_eq!(
            extract_supported_url("  https://youtu.be/dQw4w9WgXcQ  "),
            Some("https://youtu.be/dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_supported_url("смотри https://youtu.be/dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            extract_supported_url("https://youtu.be/dQw4w9WgXcQ вот"),
            None
        );
    }

    #[tokio::test]
    async fn temp_dir_is_created_and_cleaned() {
        let dir = make_temp_dir().await.expect("temp dir");
        assert!(dir.is_dir());
        let file = dir.join("x.mp4");
        tokio::fs::write(&file, b"video").await.unwrap();
        let dl = DownloadedVideo {
            path: file.clone(),
            dir: dir.clone(),
        };
        dl.cleanup().await;
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn parse_downloaded_path_uses_stdout_line() {
        let dir = std::env::temp_dir().join(format!("batek-dl-test-{}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let file = dir.join("video.mp4");
        tokio::fs::write(&file, b"ok").await.unwrap();
        let out = format!("{}\n", file.display());
        let got = parse_downloaded_path(&out, &dir).await.unwrap();
        assert_eq!(got, file);
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
