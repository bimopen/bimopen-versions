// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::{
    ProjectPresentation, Request, Response, WebArgs, WebService, WebSession, display_name,
    shared_asset, validate_request,
};
use bimv_core::ProjectId;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

const MAX_WORKSPACE_BYTES: usize = 64 * 1024;
const MAX_REPOSITORIES: usize = 32;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    profile: Profile,
    repositories: Vec<RepositoryConfig>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    name: String,
    handle: String,
    bio: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RepositoryConfig {
    slug: String,
    path: PathBuf,
    project: ProjectId,
    title: String,
    model_name: Option<String>,
    description: Option<String>,
    #[serde(default)]
    featured: bool,
}

// Only this projection crosses the web boundary. Paths stay in the manifest.
#[derive(Serialize)]
struct RepositoryCard {
    href: String,
    title: String,
    model_name: Option<String>,
    description: Option<String>,
    featured: bool,
}

#[derive(Serialize)]
struct Catalog {
    profile: Profile,
    repositories: Vec<RepositoryCard>,
}

pub(super) struct Workspace {
    session: WebSession,
    catalog: Vec<u8>,
    single: Option<WebService>,
    repositories: BTreeMap<String, WebService>,
}

impl Workspace {
    pub(super) fn open(args: WebArgs, session: WebSession) -> Result<Self> {
        if let Some(path) = args.workspace {
            return Self::from_manifest(&path, session);
        }
        let path = args.path.ok_or("expected a repository path")?;
        let project = args.project.ok_or("expected project identity")?;
        Self::single(WebService::open(
            &path,
            project,
            args.presentation,
            session,
            &args.scene_files,
            args.save_scenes,
        )?)
    }

    pub(super) fn single(single: WebService) -> Result<Self> {
        let session = single.session.clone();
        let card = RepositoryCard {
            href: "/".into(),
            title: single
                .presentation
                .title
                .clone()
                .unwrap_or_else(|| "Local model project".into()),
            model_name: single.presentation.model_name.clone(),
            description: None,
            featured: true,
        };
        let catalog = Catalog {
            profile: Profile {
                name: "Local user".into(),
                handle: "local".into(),
                bio: None,
            },
            repositories: vec![card],
        };
        Ok(Self {
            session,
            catalog: serde_json::to_vec(&catalog)?,
            single: Some(single),
            repositories: BTreeMap::new(),
        })
    }

    fn from_manifest(path: &Path, session: WebSession) -> Result<Self> {
        let bytes = crate::input::read_regular(
            path,
            MAX_WORKSPACE_BYTES,
            "web workspace",
            "web workspace bytes",
        )?;
        let Manifest {
            mut profile,
            repositories,
        } = serde_json::from_slice(&bytes)?;
        if repositories.len() > MAX_REPOSITORIES {
            return Err("web workspace supports at most 32 repositories".into());
        }
        profile.name = display_name(&profile.name)?;
        validate_slug(&profile.handle)?;
        validate_description(profile.bio.as_deref())?;
        let directory = path.parent().unwrap_or_else(|| Path::new("."));
        let mut paths = BTreeSet::new();
        let mut cards = Vec::new();
        let mut services = BTreeMap::new();
        for entry in repositories {
            validate_slug(&entry.slug)?;
            if services.contains_key(&entry.slug) {
                return Err("web workspace contains a duplicate repository slug".into());
            }
            let canonical = directory.join(entry.path).canonicalize()?;
            if !paths.insert(canonical.clone()) {
                return Err("web workspace contains a duplicate repository path".into());
            }
            let title = display_name(&entry.title)?;
            let model_name = entry.model_name.as_deref().map(display_name).transpose()?;
            validate_description(entry.description.as_deref())?;
            let service = WebService::open(
                &canonical,
                entry.project,
                ProjectPresentation {
                    title: Some(title.clone()),
                    model_name: model_name.clone(),
                },
                session.clone(),
                &[],
                false,
            )?;
            cards.push(RepositoryCard {
                href: format!("/r/{}/", entry.slug),
                title,
                model_name,
                description: entry.description,
                featured: entry.featured,
            });
            services.insert(entry.slug, service);
        }
        let catalog = serde_json::to_vec(&Catalog {
            profile,
            repositories: cards,
        })?;
        Ok(Self {
            session,
            catalog,
            single: None,
            repositories: services,
        })
    }

    pub(super) fn respond(&mut self, mut request: Request) -> Response {
        if let Err((status, message)) = validate_request(&self.session, &request) {
            return Response::text(status, message);
        }
        if request.method == "GET" {
            let path = request
                .target
                .split_once('?')
                .map_or(request.target.as_str(), |(path, _)| path);
            if path == "/profile" || path == "/" && self.single.is_none() {
                return Response::asset(
                    200,
                    "text/html; charset=utf-8",
                    include_str!("../webui/profile.html"),
                );
            }
            if request.target == "/api/profile" {
                return Response::json(200, self.catalog.clone());
            }
            if let Some(asset) = shared_asset(&request.target) {
                return asset;
            }
        }
        if let Some((slug, tail)) = request
            .target
            .strip_prefix("/r/")
            .and_then(|route| route.split_once('/'))
        {
            if (tail.is_empty() || tail.starts_with("api/"))
                && let Some(service) = self.repositories.get_mut(slug)
            {
                request.target = format!("/{tail}");
                return service.respond(&request);
            }
            return Response::text(404, "Repository route not found");
        }
        self.single.as_mut().map_or_else(
            || Response::text(404, "Not found"),
            |service| service.respond(&request),
        )
    }
}

fn validate_slug(slug: &str) -> Result<()> {
    if !slug.is_empty()
        && slug.len() <= 64
        && slug
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
    {
        return Ok(());
    }
    Err("workspace handles and repository slugs must use 1 to 64 lowercase letters, digits, hyphens or underscores".into())
}

fn validate_description(value: Option<&str>) -> Result<()> {
    if value.is_some_and(|value| value.len() > 600 || value.chars().any(char::is_control)) {
        return Err(
            "workspace descriptions must contain at most 600 bytes of printable text".into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bimv_core::Repository;
    use clap::Parser;
    use serde_json::{Value, json};
    use std::fs;

    #[derive(Parser)]
    struct TestCommand {
        #[command(flatten)]
        web: WebArgs,
    }

    fn session() -> WebSession {
        WebSession {
            host: "127.0.0.1:1234".into(),
            token: [12; 32],
        }
    }

    fn request(target: &str, authorized: bool) -> Request {
        Request {
            method: "GET".into(),
            target: target.into(),
            host: Some(session().host),
            origin: None,
            authorization: authorized.then(|| format!("Bearer {}", hex::encode(session().token))),
            content_type: None,
            content_length: None,
            transfer_encoding: false,
            body: Vec::new(),
        }
    }

    #[test]
    fn configured_profile_and_project_routes_use_one_guarded_session() {
        let directory = tempfile::tempdir().unwrap();
        let a = ProjectId::from_bytes([1; 16]);
        let b = ProjectId::from_bytes([2; 16]);
        drop(Repository::create(directory.path().join("hidden-a"), a).unwrap());
        drop(Repository::create(directory.path().join("hidden-b"), b).unwrap());
        let path = directory.path().join("workspace.json");
        fs::write(&path, json!({
            "profile": {"name": "Workspace owner", "handle": "owner"},
            "repositories": [
                {"slug": "a", "path": "hidden-a", "project": a, "title": "First", "featured": true},
                {"slug": "b", "path": "hidden-b", "project": b, "title": "Second"}
            ]
        }).to_string()).unwrap();
        let mut workspace = Workspace::from_manifest(&path, session()).unwrap();
        let home = workspace.respond(request("/?tab=repositories", false));
        assert_eq!(home.status, 200);
        assert!(
            String::from_utf8(home.body)
                .unwrap()
                .contains("profile-content")
        );
        assert_eq!(
            workspace.respond(request("/api/profile", false)).status,
            403
        );
        assert_eq!(
            workspace.respond(request("/r/a/api/project", false)).status,
            403
        );
        let mut wrong_origin = request("/r/a/api/project", true);
        wrong_origin.origin = Some("http://localhost:1234".into());
        assert_eq!(workspace.respond(wrong_origin).status, 403);
        let profile_bytes = workspace.respond(request("/api/profile", true)).body;
        let profile_text = String::from_utf8(profile_bytes).unwrap();
        assert!(!profile_text.contains("hidden-"));
        let catalog: Value = serde_json::from_str(&profile_text).unwrap();
        assert_eq!(catalog["profile"]["handle"], "owner");
        assert_eq!(catalog["repositories"][0]["href"], "/r/a/");
        assert_eq!(catalog["repositories"][1]["title"], "Second");
        for (slug, project) in [("a", a), ("b", b)] {
            let endpoint = format!("/r/{slug}/api/project");
            let response = workspace.respond(request(&endpoint, true));
            assert_eq!(response.status, 200);
            let data: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(data["project"], project.to_string());
        }
        assert_eq!(
            workspace
                .respond(request("/r/missing/api/project", true))
                .status,
            404
        );
        assert_eq!(
            workspace
                .respond(request("/r/a/../b/api/project", true))
                .status,
            404
        );
    }

    #[test]
    fn workspace_rejects_mismatched_projects_and_duplicate_paths() {
        let directory = tempfile::tempdir().unwrap();
        let project = ProjectId::from_bytes([4; 16]);
        let repo = directory.path().join("single");
        drop(Repository::create(&repo, project).unwrap());
        let path = directory.path().join("workspace.json");
        let mut manifest = json!({
            "profile": {"name": "Local", "handle": "local"},
            "repositories": [
                {"slug": "one", "path": "single", "project": ProjectId::from_bytes([5; 16]), "title": "First"}
            ]
        });
        fs::write(&path, manifest.to_string()).unwrap();
        assert!(
            Workspace::from_manifest(&path, session())
                .err()
                .unwrap()
                .to_string()
                .contains("project identity")
        );
        manifest["repositories"][0]["project"] = json!(project);
        manifest["repositories"].as_array_mut().unwrap().push(
            json!({"slug": "two", "path": "./single", "project": project, "title": "Second"}),
        );
        fs::write(&path, manifest.to_string()).unwrap();
        assert!(
            Workspace::from_manifest(&path, session())
                .err()
                .unwrap()
                .to_string()
                .contains("duplicate repository path")
        );
    }

    #[test]
    fn cli_keeps_single_repository_mode_and_excludes_mixed_arguments() {
        let project = "01010101010101010101010101010101";
        assert!(TestCommand::try_parse_from(["web", "--workspace", "workspace.json"]).is_ok());
        assert!(TestCommand::try_parse_from(["web", "repo", "--project", project]).is_ok());
        assert!(TestCommand::try_parse_from(["web", "repo"]).is_err());
        assert!(
            TestCommand::try_parse_from([
                "web",
                "repo",
                "--project",
                project,
                "--workspace",
                "workspace.json"
            ])
            .is_err()
        );
    }
}
