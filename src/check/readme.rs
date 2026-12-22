use std::io::Cursor;
use std::ops::Range;
use std::sync::LazyLock;

use comrak::nodes::{Ast as MdAst, LineColumn, NodeList, NodeValue as MdNode, Sourcepos};
use html5ever::tendril::TendrilSink;
use regex::Regex;
use typst::diag::SourceDiagnostic;
use typst::syntax::{
    FileId, Lines, RangeMapper, RootedPath, Source, SyntaxKind, SyntaxMode, SyntaxNode, VirtualPath,
};
use typst_kit::files::FsRoot;
use url::Url;

use crate::check::codes::Code;
use crate::check::compile::{self, Compile};
use crate::check::diagnostics::{Diagnostic, Docs, Label};
use crate::check::manifest::Manifest;
use crate::check::path::PackageFile;
use crate::check::{Diagnostics, imports, kebab_case};
use crate::world::{ExampleWorld, SystemWorld};

pub struct Readme {
    pub text: String,
    pub linked_files: Vec<PackageFile>,
    pub examples: Vec<Example>,
}

/// A code block in the readme with `typ` or `typst` as the language, or that
/// has no language specified and is inferred to be a Typst example.
pub struct Example {
    pub action: ExampleAction,
    pub mode: SyntaxMode,
    /// Whether there was no language tag specified on the code block, and the
    /// block was inferred to be Typst markup.
    pub inferred: bool,
    /// The range of lines inside the readme.
    pub line_ranges: Vec<Range<usize>>,
    pub text: String,
}

#[derive(Default, Copy, Clone, Eq, PartialEq)]
pub enum ExampleAction {
    /// If a code block has no attributes specified, assume it should compile.
    #[default]
    Compile,
    /// An example with the `no-run` attribute.
    NoRun,
    /// An example with the `ignore` attribute.
    Ignore,
}

pub fn check(diags: &mut Diagnostics, package_dir: &FsRoot) -> Option<Readme> {
    // check syntax, versions and kebab-case
    // warn on unsupported gfm features
    let Ok(text) = std::fs::read_to_string(package_dir.path().join("README.md")) else {
        Diagnostic::error(Code::ReadmeIo)
            .with_message("Failed to read README.md")
            .emit(diags);
        return None;
    };

    let arena = comrak::Arena::new();
    let md_ast = comrak::parse_document(
        &arena,
        &text,
        &comrak::Options {
            // Try to be faithful to the Universe parser
            extension: comrak::options::Extension {
                strikethrough: true,
                tagfilter: true,
                table: true,
                header_ids: Some(String::new()),
                footnotes: true,
                // The following extensions are not enabled on Universe, but
                // their usage is common in READMEs and we want to warn about
                // their usage.
                tasklist: true,
                alerts: true,
                ..Default::default()
            },
            ..Default::default()
        },
    );

    let mut readme = Readme {
        text,
        linked_files: Vec::new(),
        examples: Vec::new(),
    };

    for node in md_ast.descendants() {
        let md_node = &*node.data.borrow();
        match &md_node.value {
            // Check that alert blocks are not used
            MdNode::Alert(_) => {
                Diagnostic::warn(Code::ReadmeUnsupportedExtensionAlert)
                    .with_message("GFM alert boxes are not supported on Typst Universe.")
                    .with_label(readme_label(&readme, md_node.sourcepos))
                    .with_docs_link(Docs::DOCS_GFM)
                    .emit(diags);
            }
            // Also check for checklists
            MdNode::List(NodeList {
                is_task_list: true, ..
            }) => {
                Diagnostic::warn(Code::ReadmeUnsupportedExtensionTasklist)
                    .with_message("GFM task lists are not supported on Typst Universe.")
                    .with_label(readme_label(&readme, md_node.sourcepos))
                    .with_docs_link(Docs::DOCS_GFM)
                    .emit(diags);
            }
            // Typst examples linting
            MdNode::CodeBlock(code_block) => {
                check_readme_code_block(diags, &mut readme, code_block, md_node);
            }
            // Check if all links are valid.
            MdNode::Link(link) => {
                check_readme_link_url(diags, package_dir, &mut readme, md_node, &link.url);
            }
            // Check all image URLs are valid and alt text is specified.
            MdNode::Image(link) => {
                // The alternative description is stored a text child node.
                let mut alt = String::new();
                for child in node.descendants() {
                    if let Some(text) = child.data().value.text() {
                        alt.push_str(text);
                    }
                }
                check_image_alternative_description(diags, &readme, md_node, &alt);

                check_readme_link_url(diags, package_dir, &mut readme, md_node, &link.url);
            }
            MdNode::HtmlBlock(html) => {
                check_readme_html(diags, package_dir, &mut readme, md_node, &html.literal);
            }
            MdNode::HtmlInline(html) => {
                check_readme_html(diags, package_dir, &mut readme, md_node, html);
            }
            _ => (),
        }
    }

    Some(readme)
}

pub fn check_example(
    diags: &mut Diagnostics,
    manifest: &Manifest,
    world: &SystemWorld,
    example: &Example,
) {
    if example.action == ExampleAction::Ignore {
        return;
    }

    let readme_id = readme_file_id();
    let mut root = match example.mode {
        SyntaxMode::Markup => typst::syntax::parse(&example.text),
        SyntaxMode::Math => typst::syntax::parse_math(&example.text),
        SyntaxMode::Code => typst::syntax::parse_code(&example.text),
    };

    // Create a range mapped source.
    let ranges = example.line_ranges.iter().cloned();
    let mapper = RangeMapper::new(ranges).expect("invalid mapped range");
    root.synthesize_mapped(readme_id, &mapper)
        .expect("invalid mapped range");

    // HACK: `typst_eval::eval()` currently assumes markup as the root node, so
    // we wrap math and code nodes into a markup node.
    root = match example.mode {
        SyntaxMode::Markup => root,
        SyntaxMode::Math => SyntaxNode::inner(SyntaxKind::Markup, vec![root]),
        SyntaxMode::Code => SyntaxNode::inner(
            SyntaxKind::Markup,
            // HACK: `SyntaxKind::Code` doesn't cast to an expression, so we
            // need to wrap it in an additional node that is.
            vec![SyntaxNode::inner(SyntaxKind::CodeBlock, vec![root])],
        ),
    };

    let source = Source::with_root(readme_id, example.text.clone(), root);

    kebab_case::check_ast(diags, world, source.root(), true);
    imports::check_ast(diags, world, source.root());

    let compile = Compile::ReadmeExample(example.mode, example.inferred);
    if example.action == ExampleAction::NoRun {
        // Only convert syntax errors if the example shouldn't be run, otherwise
        // they will be returned in the compile output.
        let (errors, warnings) = source.root().errors_and_warnings();
        let iter = errors
            .into_iter()
            .chain(warnings)
            .map(|diag| (SourceDiagnostic::from(diag), None));
        diags.emit_many(
            compile::convert_diagnostics(world, compile, iter).map(|diag| {
                diag.with_hint(
                    "This readme example was tagged `no-run`, in order \
                     to also ignore syntax errors use `ignore`",
                )
            }),
        );
        return;
    }

    let world = ExampleWorld::new(world, source);
    compile::check(diags, manifest, &world, compile);
}

fn check_readme_code_block(
    diags: &mut Diagnostics,
    readme: &mut Readme,
    block: &comrak::nodes::NodeCodeBlock,
    md_node: &MdAst,
) {
    // Only handle fenced code blocks; ignore indented ones.
    if !(block.fenced && block.closed) {
        return;
    }

    let info = block.info.to_ascii_lowercase();
    let mut info = info.split_whitespace();

    // Infer code blocks without a language to be Typst markup.
    let lang = info.next();
    let inferred = lang.is_none();
    let mode = match lang {
        Some("typ" | "typst") | None => SyntaxMode::Markup,
        Some("typm") => SyntaxMode::Math,
        Some("typc") => SyntaxMode::Code,
        // Ignore code blocks with other languages.
        Some(_) => return,
    };

    // Parse attributes
    let mut action = None;
    let info_pos = {
        let start = md_node
            .sourcepos
            .start
            .column_add(block.fence_length as isize);
        // `comrak` uses 1-based end-inclusive indices.
        let end = start.column_add(block.info.len() as isize - 1);
        Sourcepos { start, end }
    };
    for info in info {
        let attr = match info {
            "no-run" => ExampleAction::NoRun,
            "ignore" => ExampleAction::Ignore,
            _ => {
                Diagnostic::error(Code::ReadmeExampleAttributeUnknown)
                    .with_message(format!("Unknown readme example attribute: `{info}`"))
                    .with_hint("Available attributes are `no-run` and `ignore`")
                    .with_docs_link(Docs::DOCS_README_EXAMPLES)
                    .with_label(readme_label(readme, info_pos))
                    .emit(diags);
                break;
            }
        };
        if action.is_some() {
            Diagnostic::error(Code::ReadmeExampleAttributeMultiple)
                .with_message("Readme example has multiple attributes")
                .with_label(readme_label(readme, info_pos))
                .with_hint("Only one attribute can be specified")
                .with_docs_link(Docs::DOCS_README_EXAMPLES)
                .emit(diags);
            break;
        }
        action = Some(attr);
    }

    let file = Lines::new(&readme.text);
    let line_ranges = (md_node.sourcepos.start.line..md_node.sourcepos.end.line - 1)
        .zip(block.literal.split_inclusive('\n'))
        .map(|(line_idx, literal_line)| {
            let line_range = file.line_to_range(line_idx).expect("line to be present");
            let file_line = &file.text()[line_range.clone()];
            let Some(prefix) = file_line.strip_suffix(literal_line) else {
                unreachable!(
                    "literal line should be a suffix of the readme line:\n\
                     {file_line:?}\n{literal_line:?}"
                );
            };
            line_range.start + prefix.len()..line_range.end
        })
        .collect();

    readme.examples.push(Example {
        mode,
        inferred,
        action: action.unwrap_or(ExampleAction::Compile),
        line_ranges,
        text: block.literal.clone(),
    });
}

fn check_readme_html(
    diags: &mut Diagnostics,
    package_dir: &FsRoot,
    readme: &mut Readme,
    node: &MdAst,
    html: &str,
) {
    let parser = html5ever::parse_fragment(
        markup5ever_rcdom::RcDom::default(),
        html5ever::ParseOpts::default(),
        html5ever::QualName::new(
            Some(html5ever::Prefix::from("")),
            html5ever::Namespace::from(""),
            html5ever::LocalName::from(""),
        ),
        Vec::new(),
        false,
    );

    let dom = parser
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
        .expect("read_from only returns IO errors, which shouldn't happen for Cursor");

    check_html_elems(diags, package_dir, readme, node, &dom.document);
}

fn check_html_elems(
    diags: &mut Diagnostics,
    package_dir: &FsRoot,
    readme: &mut Readme,
    md_node: &MdAst,
    node: &markup5ever_rcdom::Node,
) {
    // Width (`200w`) or pixel density (`4x`) specifier
    static SIZE_SPECIFIER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r" ([0-9]+w|([0-9]+)?(\.)?[0-9]+x)$").unwrap());

    for child in node.children.borrow().iter() {
        if let markup5ever_rcdom::NodeData::Element { name, attrs, .. } = &child.data {
            let name: &str = name.local.as_ref();
            let attrs = attrs.borrow();
            match name {
                // Check images
                "img" | "source" => {
                    if name == "img" {
                        let alt = attr_value(&attrs, "alt").unwrap_or("");
                        check_image_alternative_description(diags, readme, md_node, alt);
                    }

                    if let Some(src) = attr_value(&attrs, "src") {
                        check_readme_link_url(diags, package_dir, readme, md_node, src);
                    }
                    if let Some(srcset) = attr_value(&attrs, "srcset") {
                        for mut src in srcset.split(',').map(str::trim) {
                            // Trim width or density specifier.
                            if let Some(specifier) = SIZE_SPECIFIER.find(src) {
                                src = src[..specifier.start()].trim();
                            }
                            check_readme_link_url(diags, package_dir, readme, md_node, src);
                        }
                    }
                }
                // Check anchor elements.
                "a" => {
                    if let Some(href) = attr_value(&attrs, "href") {
                        check_readme_link_url(diags, package_dir, readme, md_node, href);
                    }
                }
                _ => (),
            }
        }

        check_html_elems(diags, package_dir, readme, md_node, child);
    }

    fn attr_value<'a>(attrs: &'a [html5ever::Attribute], name: &str) -> Option<&'a str> {
        let attr = attrs.iter().find(|a| &a.name.local == name)?;
        Some(&*attr.value)
    }
}

fn check_readme_link_url(
    diags: &mut Diagnostics,
    package_dir: &FsRoot,
    readme: &mut Readme,
    md_node: &MdAst,
    url_text: &str,
) {
    let url_text = url_text.trim();

    // Allow links that are only fragments: `#readme-section`.
    if url_text.starts_with("#") {
        // TODO: Consider validating that the fragment is valid.
        return;
    }

    let url_error = match Url::parse(url_text) {
        Ok(url) => {
            check_repo_file_url(diags, readme, md_node, url.as_str());

            return;
        }
        Err(error) => error,
    };

    let invalid_url_error = || {
        Diagnostic::error(Code::ReadmeLinkInvalidUrl)
            .with_message(format!("Invalid url: `{url_text}`\n{url_error}"))
            .with_label(readme_label(readme, md_node.sourcepos))
    };

    // The link couldn't be parsed as a URL, assume it's a local file.
    let file_url = format!("file:///{url_text}");
    let Ok(url) = Url::parse(&file_url) else {
        diags.emit(invalid_url_error());
        return;
    };

    // The percent encodng (if any) should be valid, since it the url has been
    // parsed successfully.
    let absolute_path = percent_encoding::percent_decode_str(url.path())
        .decode_utf8()
        .unwrap();

    // Don't allow URL with empty paths. If the path consists only of the root
    // component that we added above, the path was completely empty before.
    if absolute_path == "/" {
        diags.emit(invalid_url_error());
        return;
    }

    // Check if the local file exists.
    let path = match PackageFile::from_virtual(package_dir, absolute_path.as_ref()) {
        Ok(path) => path,
        Err(err) => {
            Diagnostic::error(Code::ReadmeLinkInvalidPath)
                .with_message(format!("invalid readme link `{absolute_path}` ({err})"))
                .with_label(readme_label(readme, md_node.sourcepos))
                .emit(diags);
            return;
        }
    };

    match path.full().metadata() {
        Ok(meta) => {
            if meta.is_file() {
                readme.linked_files.push(path);
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Diagnostic::error(Code::ReadmeLinkFileNotFound)
                .with_message(format!("Linked file not found: `{absolute_path}`."))
                .with_hint(
                    "Make sure to commit all linked files and \
                     possibly add them to the `exclude` list.",
                )
                .with_hint(format!(
                    "The link `{url_text}` was assumed to be a local file \
                     because it couldn't be parsed as an URL ({url_error})"
                ))
                .with_docs_link(Docs::WHAT_TO_EXCLUDE)
                .with_label(readme_label(readme, md_node.sourcepos))
                .emit(diags);
        }
        Err(err) => Diagnostic::error(Code::Io)
            .with_message(format!("Failed to read metadata ({err})"))
            .with_label(readme_label(readme, md_node.sourcepos))
            .emit(diags),
    }
}

const DEFAULT_BRANCHES: [&str; 2] = ["main", "master"];

fn check_repo_file_url(diags: &mut Diagnostics, readme: &Readme, md_node: &MdAst, url: &str) {
    static GITHUB_URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^https://github.com/([^/]+)/([^/]+)/(?:blob|tree)/([^/]+)/(.+)$").unwrap()
    });
    static GITHUB_RAW_URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^https://raw.githubusercontent.com/([^/]+)/([^/]+)/(?:refs/heads/)?([^/]+)/(.+)$",
        )
        .unwrap()
    });
    static GITLAB_URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^https://gitlab.com/([^/]+)/([^/]+)/-/(?:raw|blob|tree)/([^/]+)/(.+)$")
            .unwrap()
    });
    static CODEBERG_URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^https://codeberg.org/([^/]+)/([^/]+)/(?:raw|src)/branch/([^/]+)/(.+)$")
            .unwrap()
    });

    enum Host {
        Github,
        Gitlab,
        Codeberg,
    }

    let (host, captures) = if let Some(captures) =
        (GITHUB_URL.captures(url)).or_else(|| GITHUB_RAW_URL.captures(url))
    {
        (Host::Github, captures)
    } else if let Some(captures) = GITLAB_URL.captures(url) {
        (Host::Gitlab, captures)
    } else if let Some(captures) = CODEBERG_URL.captures(url) {
        (Host::Codeberg, captures)
    } else {
        return;
    };

    let user = captures.get(1).unwrap().as_str();
    let repo = captures.get(2).unwrap().as_str();
    let branch = captures.get(3).unwrap().as_str();
    let path = captures.get(4).unwrap().as_str();

    if !DEFAULT_BRANCHES.contains(&branch) {
        return;
    }

    let name = match host {
        Host::Github => "GitHub",
        Host::Gitlab => "Gitlab",
        Host::Codeberg => "Codeberg",
    };

    let non_raw_url = match host {
        Host::Github => format!("https://github.com/{user}/{repo}/blob/{branch}/{path}"),
        Host::Gitlab => format!("https://gitlab.com/{user}/{repo}/-/blob/{branch}/{path}"),
        Host::Codeberg => format!("https://codeberg.org/{user}/{repo}/src/branch/{branch}/{path}"),
    };

    Diagnostic::warn(Code::ReadmeLinkRepoDefaultBranch(url.into()))
        .with_message(format!(
            "{name} URL links to default branch: `{url}`.\n\n\
             Consider using a link to a specific tag/release or a permalink to a \
             commit instead. This will ensure that the linked resource always \
             matches this version of the package.\n\n\
             You can create a permalink here: {non_raw_url}\n\n\
             Alternatively you can also link to a local file. This is  preferred \
             if the linked file is already present in the submitted package."
        ))
        .with_docs_link(Docs::DOCS_LINKING_RESOURCES)
        .with_label(readme_label(readme, md_node.sourcepos))
        .emit(diags);
}

fn check_image_alternative_description(
    diags: &mut Diagnostics,
    readme: &Readme,
    md_node: &MdAst,
    alt: &str,
) {
    // Don't use `\w` because that would also include Chinese or similar
    // character categories, which don't use whitespace to separate words.
    static SINGLE_WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\p{Cased_Letter}\p{Number}\-_]+\w$").unwrap());
    static SINGLE_LETTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\w$").unwrap());

    let alt = alt.trim();
    if alt.is_empty() {
        Diagnostic::error(Code::ReadmeImageMissingAlt)
            .with_message(
                "Missing alternative description for image. \
                 Please add a short description to make this image more accessible.",
            )
            .with_docs_link(Docs::DOCS_IMAGE_ALT)
            .with_label(readme_label(readme, md_node.sourcepos))
            .emit(diags);
    } else if SINGLE_WORD.is_match(alt) || SINGLE_LETTER.is_match(alt) {
        Diagnostic::warn(Code::ReadmeImageInadequateAlt(alt.into()))
            .with_message(format!(
                "Possibly inadequate alternative description for image: `{alt}`. \
                 Please add a short description to make this image more accessible."
            ))
            .with_docs_link(Docs::DOCS_IMAGE_ALT)
            .with_label(readme_label(readme, md_node.sourcepos))
            .emit(diags);
    }
}

fn readme_label(readme: &Readme, pos: Sourcepos) -> Label {
    Label::new(readme_file_id(), sourcepos_to_range(readme, pos))
}

fn sourcepos_to_range(readme: &Readme, pos: Sourcepos) -> Range<usize> {
    fn byte_offset(s: &str, pos: LineColumn) -> usize {
        let line_offset = line_offset(s, pos);
        line_offset + pos.column
    }

    // `LineColumn::column` is 1-indexed.
    let start = byte_offset(&readme.text, pos.start) - 1;
    // `Sourcepos::end` is end-inclusive (byte-wise), and thus `offset + 1 - 1`.
    let end = byte_offset(&readme.text, pos.end);

    start..end
}

fn line_offset(s: &str, pos: LineColumn) -> usize {
    // `LineColumn` uses 1-indexed line numbers.
    s.split_inclusive('\n')
        .take(pos.line - 1)
        .map(str::len)
        .sum::<usize>()
}

fn readme_file_id() -> FileId {
    FileId::new(RootedPath::new(
        typst::syntax::VirtualRoot::Project,
        VirtualPath::new("README.md").unwrap(),
    ))
}
