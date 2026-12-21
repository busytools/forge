//! Runtime behaviour tests for the shipped office scripts.
//!
//! Each skill's files are materialized from `shipped_skills()` (the bytes the
//! installer writes) into a temp dir, then executed with `python3` against
//! fixture packages under temp dirs. A pure-stdlib `defusedxml` shim plus
//! `lxml` and `PIL` import poisons on PYTHONPATH keep CI pip-free.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use forge_skills::shipped_skills;
use tempfile::TempDir;

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

struct Office {
    _tmp: TempDir,
    root: PathBuf,
    shim: PathBuf,
    docx: PathBuf,
    pptx: PathBuf,
}

impl Office {
    fn new() -> TestResult<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_path_buf();
        let shim = write_shim(&root)?;
        let docx = materialize(&root, "forge-docx")?;
        let pptx = materialize(&root, "forge-pptx")?;
        Ok(Self { _tmp: tmp, root, shim, docx, pptx })
    }

    fn work(&self, name: &str) -> TestResult<PathBuf> {
        let dir = self.root.join("work").join(name);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn pptx_script(&self, file: &str) -> PathBuf {
        self.pptx.join("scripts").join(file)
    }

    fn docx_script(&self, file: &str) -> PathBuf {
        self.docx.join("scripts").join(file)
    }

    fn validate_script(&self) -> PathBuf {
        self.pptx.join("scripts/office/validate.py")
    }

    fn script(&self, script: &Path, args: &[&str], cwd: &Path) -> TestResult<Output> {
        let mut full = vec![path_str(script)?];
        full.extend(args.iter().map(|arg| (*arg).to_owned()));
        let borrowed: Vec<&str> = full.iter().map(String::as_str).collect();
        run_python(&self.shim, &borrowed, cwd)
    }

    fn code(&self, code: &str, args: &[&str], cwd: &Path) -> TestResult<Output> {
        let mut full = vec!["-c".to_owned(), code.to_owned()];
        full.extend(args.iter().map(|arg| (*arg).to_owned()));
        let borrowed: Vec<&str> = full.iter().map(String::as_str).collect();
        run_python(&self.shim, &borrowed, cwd)
    }
}

fn materialize(root: &Path, name: &str) -> TestResult<PathBuf> {
    let skill = shipped_skills()
        .iter()
        .find(|skill| skill.name == name)
        .ok_or_else(|| format!("{name} ships"))?;
    let dir = root.join(name);
    for &(relative, contents) in skill.files {
        let path = dir.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, contents)?;
    }
    Ok(dir)
}

fn write_shim(root: &Path) -> TestResult<PathBuf> {
    let shim = root.join("shim");
    fs::create_dir_all(shim.join("defusedxml"))?;
    fs::create_dir_all(shim.join("lxml"))?;
    fs::create_dir_all(shim.join("PIL"))?;
    fs::write(shim.join("defusedxml/__init__.py"), "")?;
    fs::write(
        shim.join("defusedxml/common.py"),
        "class DefusedXmlException(Exception):\n    pass\n",
    )?;
    fs::write(
        shim.join("defusedxml/ElementTree.py"),
        r#"import io
from xml.etree.ElementTree import Element, ElementTree, ParseError
from xml.etree.ElementTree import fromstring as _fromstring
from xml.etree.ElementTree import iterparse as _iterparse
from xml.etree.ElementTree import parse as _parse
from defusedxml.common import DefusedXmlException


def _check(text):
    if isinstance(text, bytes):
        text = text.decode("utf-8", "ignore")
    if isinstance(text, str) and ("<!DOCTYPE" in text or "<!ENTITY" in text):
        raise DefusedXmlException("DTD and entity declarations are forbidden")


def fromstring(text, parser=None):
    _check(text)
    if parser is None:
        return _fromstring(text)
    return _fromstring(text, parser=parser)


def parse(source, parser=None):
    if hasattr(source, "read"):
        data = source.read()
        _check(data)
        stream = io.BytesIO(data) if isinstance(data, bytes) else io.StringIO(data)
    else:
        with open(source, "rb") as handle:
            data = handle.read()
        _check(data)
        stream = io.BytesIO(data)
    if parser is None:
        return _parse(stream)
    return _parse(stream, parser=parser)


def iterparse(source, events=None, **kwargs):
    getvalue = getattr(source, "getvalue", None)
    if callable(getvalue):
        _check(getvalue())
    return _iterparse(source, events=events, **kwargs)
"#,
    )?;
    fs::write(
        shim.join("defusedxml/minidom.py"),
        "from xml.dom.minidom import parse, parseString\n",
    )?;
    fs::write(
        shim.join("lxml/__init__.py"),
        "raise ImportError('lxml unavailable in the test shim')\n",
    )?;
    fs::write(
        shim.join("PIL/__init__.py"),
        "raise ImportError('Pillow unavailable in the test shim')\n",
    )?;
    Ok(shim)
}

fn path_str(path: &Path) -> TestResult<String> {
    match path.to_str() {
        Some(text) => Ok(text.to_owned()),
        None => Err(format!("path is not utf-8: {}", path.display()).into()),
    }
}

fn python_env(shim: &Path) -> TestResult<std::ffi::OsString> {
    let mut paths = vec![shim.to_path_buf()];
    if let Some(existing) = std::env::var_os("PYTHONPATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    Ok(std::env::join_paths(paths)?)
}

fn run_python(shim: &Path, args: &[&str], cwd: &Path) -> TestResult<Output> {
    let mut command = Command::new("python3");
    command.args(args);
    command
        .current_dir(cwd)
        .env("PYTHONPATH", python_env(shim)?)
        .env("PYTHONDONTWRITEBYTECODE", "1");
    Ok(command.output()?)
}

fn combined(output: &Output) -> String {
    format!(
        "status: {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn assert_ok(output: &Output, label: &str) -> TestResult<()> {
    if output.status.success() {
        return Ok(());
    }
    Err(format!("{label} failed: {}", combined(output)).into())
}

fn assert_stderr_clean_error(output: &Output, label: &str) -> TestResult<()> {
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("Traceback") {
        return Err(format!("{label} stderr has a traceback: {}", combined(output)).into());
    }
    if !stderr.lines().any(|line| line.starts_with("Error: ")) {
        return Err(format!("{label} stderr has no Error line: {}", combined(output)).into());
    }
    Ok(())
}

fn assert_refused(output: &Output, label: &str, code: i32, needles: &[&str]) -> TestResult<()> {
    if output.status.code() != Some(code) {
        return Err(format!(
            "{label} expected exit {code}, got {:?}: {}",
            output.status.code(),
            combined(output)
        )
        .into());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    for needle in needles {
        if !stderr.contains(needle) {
            return Err(format!("{label} stderr lacks {needle:?}: {}", combined(output)).into());
        }
    }
    assert_stderr_clean_error(output, label)?;
    Ok(())
}

fn assert_stderr_line(stderr: &str, line: &str) -> TestResult<()> {
    if stderr.lines().any(|candidate| candidate == line) {
        return Ok(());
    }
    Err(format!("stderr lacks exact line {line:?}: {stderr:?}").into())
}

fn assert_stderr_line_starting_with(stderr: &str, prefix: &str) -> TestResult<()> {
    if stderr.lines().any(|candidate| candidate.starts_with(prefix)) {
        return Ok(());
    }
    Err(format!("stderr lacks a line starting with {prefix:?}: {stderr:?}").into())
}

fn set_mode(path: &Path, mode: u32) -> TestResult<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

fn write_file(root: &Path, relative: &str, contents: &str) -> TestResult<()> {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, contents)?;
    Ok(())
}

fn snapshot(root: &Path) -> TestResult<BTreeMap<PathBuf, Vec<u8>>> {
    let mut entries = BTreeMap::new();
    collect(root, root, &mut entries)?;
    Ok(entries)
}

fn collect(root: &Path, dir: &Path, entries: &mut BTreeMap<PathBuf, Vec<u8>>) -> TestResult<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let relative = path.strip_prefix(root)?.to_path_buf();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path)?;
            entries.insert(relative, format!("symlink -> {}", target.display()).into_bytes());
        } else if meta.is_dir() {
            collect(root, &path, entries)?;
        } else {
            entries.insert(relative, fs::read(&path)?);
        }
    }
    Ok(())
}

const SLIDE: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld>
</p:sld>
"#;

const LAYOUT: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" type="blank">
  <p:cSld name="Blank"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld>
</p:sldLayout>
"#;

const MASTER: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldMaster xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld>
  <p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst>
</p:sldMaster>
"#;

const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
  <Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>
  <Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/>
</Types>
"#;

const CONTENT_TYPES_NO_SLIDE: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
  <Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/>
</Types>
"#;

const PRES_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="slideLayouts/slideLayout1.xml"/>
</Relationships>
"#;

const PRES_RELS_NO_SLIDE: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="slideLayouts/slideLayout1.xml"/>
</Relationships>
"#;

const PRES_RELS_PREFIXED: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<rel:Relationships xmlns:rel="http://schemas.openxmlformats.org/package/2006/relationships">
  <rel:Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>
  <rel:Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>
  <rel:Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="slideLayouts/slideLayout1.xml"/>
</rel:Relationships>
"#;

const SLIDE_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
</Relationships>
"#;

const SLIDE_RELS_CRAFTED_TAGS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/tags" Target="../tags%22/%3E%3CInjected%20z%3D%22x/tag1.xml"/>
</Relationships>
"#;

const SLIDE_RELS_LEGIT_TAGS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/tags" Target="../tags/tag1.xml"/>
</Relationships>
"#;

const SLIDE_RELS_TAGS_QUOTE_IN_NAME: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/tags" Target="../tags/tag%221.xml"/>
</Relationships>
"#;

const SLIDE_RELS_TAGS_ANGLE_IN_NAME: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/tags" Target="../tags/tag%22%3E%3CInjected%20z%3D%22x1.xml"/>
</Relationships>
"#;

const SLIDE_RELS_VALID_THEN_CRAFTED_TAGS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/tags" Target="../tags/tag1.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/tags" Target="../tags/tag%22%3E%3CInjected.xml"/>
</Relationships>
"#;

const TAGS_PART: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:tagLst xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:tag name="x" val="y"/></p:tagLst>
"#;

const LAYOUT_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="../slideMasters/slideMaster1.xml"/>
</Relationships>
"#;

const MASTER_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
</Relationships>
"#;

const DOC_CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>
"#;

const TRUNCATED_DOC_CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="xml" ContentType="application/xml"/>
"#;

const MALFORMED_COMMENTS_EXTENDED: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w15:commentsEx xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml">
  <w15:commentEx w15:paraId="1A2B3C4D" w15:done="0">
"#;

const WRONG_ROOT_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<foo/>
"#;

const DOC_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"/>
"#;

const DOC_RELS_ESCAPING_COMMENTS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="../../../escape.xml"/>
</Relationships>
"#;

const CRAFTED_PARENT_COMMENTS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
  <w:comment w:id="0" w:author="A" w:date="2026-01-01T00:00:00Z" w:initials="A">
    <w:p w14:paraId="x&quot;/&gt;&lt;w15:commentEx w15:paraId=&quot;inj&quot; w15:done=&quot;0&quot;/&gt;" w14:textId="77777777">
      <w:r><w:t>parent</w:t></w:r>
    </w:p>
  </w:comment>
</w:comments>
"#;

const VALID_PARENT_COMMENTS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
  <w:comment w:id="0" w:author="A" w:date="2026-01-01T00:00:00Z" w:initials="A">
    <w:p w14:paraId="1A2B3C4D" w14:textId="77777777">
      <w:r><w:t>parent</w:t></w:r>
    </w:p>
  </w:comment>
</w:comments>
"#;

const DOCUMENT: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:proofErr w:type="spellStart"/>
      <w:r><w:t>Hello</w:t></w:r>
      <w:r><w:t xml:space="preserve"> world</w:t></w:r>
      <w:proofErr w:type="spellEnd"/>
    </w:p>
  </w:body>
</w:document>
"#;

const PADDED_DOCUMENT: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body><w:p><w:r><w:t> padded </w:t></w:r></w:p></w:body>
</w:document>
"#;

fn presentation_default(sld_id_lst: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<presentation xmlns="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sldMasterIdLst><sldMasterId id="2147483648" r:id="rId1"/></sldMasterIdLst>
  {sld_id_lst}
  <sldSz cx="9144000" cy="6858000"/>
  <notesSz cx="6858000" cy="9144000"/>
</presentation>
"#
    )
}

fn presentation_prefixed(sld_id_lst: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<pm:presentation xmlns:pm="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:rel="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <pm:sldMasterIdLst><pm:sldMasterId id="2147483648" rel:id="rId1"/></pm:sldMasterIdLst>
  {sld_id_lst}
  <pm:sldSz cx="9144000" cy="6858000"/>
  <pm:notesSz cx="6858000" cy="9144000"/>
</pm:presentation>
"#
    )
}

fn presentation_dtd() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<!DOCTYPE p:presentation [<!ENTITY boom "x">]>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst>
  <p:sldIdLst><p:sldId id="256" r:id="rId2"/></p:sldIdLst>
  <p:sldSz cx="9144000" cy="6858000"/>
  <p:notesSz cx="6858000" cy="9144000"/>
</p:presentation>
"#
    .to_owned()
}

fn write_deck(dir: &Path, presentation: &str, with_slide: bool) -> TestResult<()> {
    write_file(
        dir,
        "[Content_Types].xml",
        if with_slide { CONTENT_TYPES } else { CONTENT_TYPES_NO_SLIDE },
    )?;
    write_file(dir, "ppt/presentation.xml", presentation)?;
    write_file(
        dir,
        "ppt/_rels/presentation.xml.rels",
        if with_slide { PRES_RELS } else { PRES_RELS_NO_SLIDE },
    )?;
    if with_slide {
        write_file(dir, "ppt/slides/slide1.xml", SLIDE)?;
        write_file(dir, "ppt/slides/_rels/slide1.xml.rels", SLIDE_RELS)?;
    }
    write_file(dir, "ppt/slideLayouts/slideLayout1.xml", LAYOUT)?;
    write_file(dir, "ppt/slideLayouts/_rels/slideLayout1.xml.rels", LAYOUT_RELS)?;
    write_file(dir, "ppt/slideMasters/slideMaster1.xml", MASTER)?;
    write_file(dir, "ppt/slideMasters/_rels/slideMaster1.xml.rels", MASTER_RELS)?;
    Ok(())
}

fn assert_presentation_slide_relationship(
    deck: &Path,
    rid: &str,
    target: &str,
    label: &str,
) -> TestResult<()> {
    let rels = fs::read_to_string(deck.join("ppt/_rels/presentation.xml.rels"))?;
    let needle = format!(
        "Id=\"{rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"{target}\""
    );
    if !rels.contains(&needle) {
        return Err(format!("{label} presentation rels missing {needle}: {rels}").into());
    }
    Ok(())
}

fn add_second_slide(dir: &Path) -> TestResult<()> {
    write_file(dir, "ppt/slides/slide2.xml", SLIDE)?;
    write_file(dir, "ppt/slides/_rels/slide2.xml.rels", SLIDE_RELS)?;
    let ct_path = dir.join("[Content_Types].xml");
    let ct = fs::read_to_string(&ct_path)?;
    fs::write(
        &ct_path,
        ct.replace(
            "</Types>",
            "  <Override PartName=\"/ppt/slides/slide2.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>\n</Types>",
        ),
    )?;
    let rels_path = dir.join("ppt/_rels/presentation.xml.rels");
    let rels = fs::read_to_string(&rels_path)?;
    fs::write(
        &rels_path,
        rels.replace(
            "</Relationships>",
            "  <Relationship Id=\"rId4\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"slides/slide2.xml\"/>\n</Relationships>",
        ),
    )?;
    Ok(())
}

fn write_docx(dir: &Path) -> TestResult<()> {
    write_docx_document(dir, DOCUMENT)
}

fn write_docx_document(dir: &Path, document: &str) -> TestResult<()> {
    write_file(dir, "[Content_Types].xml", DOC_CONTENT_TYPES)?;
    write_file(dir, "word/document.xml", document)?;
    write_file(dir, "word/_rels/document.xml.rels", DOC_RELS)?;
    Ok(())
}

const ZIP_DIR: &str = r#"
import sys, zipfile
from pathlib import Path
src, out = Path(sys.argv[1]), Path(sys.argv[2])
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as zf:
    for path in sorted(src.rglob("*")):
        if path.is_file():
            zf.write(path, path.relative_to(src).as_posix())
"#;

const THUMBNAIL_INFO: &str = r#"
import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import thumbnail
try:
    info = thumbnail.get_slide_info(Path(sys.argv[2]))
except thumbnail.RefusedToThumbnail as e:
    print(f"REFUSED: {e}")
    sys.exit(3)
print(json.dumps(info, sort_keys=True))
"#;

const ADD_SLIDE_LAYOUT_IMPORT: &str = r#"
import sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import add_slide
print(add_slide.create_slide_from_layout(Path(sys.argv[2]), 'evil"name.xml'))
"#;

const ADD_SLIDE_ESCAPE_PART_PATH: &str = r#"
import sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import add_slide

deck = Path(sys.argv[2])
codes = []
for call in (add_slide.create_slide_from_layout, add_slide.duplicate_slide):
    try:
        call(deck, "../../../outside.xml")
    except SystemExit as e:
        codes.append(e.code)
print(codes)
"#;

const PARSE_RELS_TARGETS: &str = r#"
import sys
import xml.etree.ElementTree as ET
root = ET.parse(sys.argv[1]).getroot()
for rel in root:
    print(rel.get("Target"))
"#;

const ZIP_ENTRY_CONTENT_HITS: &str = r"
import sys, zipfile
needle = sys.argv[2].encode()
with zipfile.ZipFile(sys.argv[1]) as zf:
    print(sum(1 for info in zf.infolist() if needle in zf.read(info)))
";

const PRES_RELS_SLIDE9: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide9.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="slideLayouts/slideLayout1.xml"/>
</Relationships>
"#;

fn zip_dir(office: &Office, src: &Path, out: &Path, cwd: &Path) -> TestResult<()> {
    let output = office.code(ZIP_DIR, &[&path_str(src)?, &path_str(out)?], cwd)?;
    assert_ok(&output, "zip fixture")
}

fn evil_name() -> &'static str {
    "slideLayout2.xml\"/><Evil a=\"b.xml"
}

#[test]
fn add_slide_refuses_traversal_and_nonconforming_sources() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("i2_traversal")?;
    let outside = base.join("outside");
    fs::create_dir_all(&outside)?;
    write_file(&outside, "secret.txt", "SECRET-TOKEN")?;
    write_file(&outside, "secret.xml", "<x>SECRET-LAYOUT</x>")?;
    let abs_secret = path_str(&outside.join("secret.txt"))?;
    let cases = [
        ("abs", abs_secret.clone()),
        ("rel", "../../../outside/secret.txt".to_owned()),
        ("layout", "slideLayout/../../../../outside/secret.xml".to_owned()),
        ("dotdot", "../slides/slide1.xml".to_owned()),
        ("backslash", "..\\slide1.xml".to_owned()),
        ("drive", "C:\\slide1.xml".to_owned()),
        ("unc", "//server/share/slide1.xml".to_owned()),
        ("empty", String::new()),
        ("txt", "slide1.txt".to_owned()),
        ("bak", "slideLayout1.xml.bak".to_owned()),
        ("digitless_slide", "slide.xml".to_owned()),
        ("digitless_layout", "slideLayout.xml".to_owned()),
        ("quote", evil_name().to_owned()),
    ];
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");
    for (index, (case, source)) in cases.iter().enumerate() {
        let deck = base.join(format!("deck-{index}"));
        write_deck(&deck, &presentation, true)?;
        fs::create_dir_all(deck.join("ppt/slideLayouts/slideLayout"))?;
        write_file(&deck, &format!("ppt/slideLayouts/{}", evil_name()), LAYOUT)?;
        write_file(&deck, "ppt/slides/slide1.txt", "DECOY")?;
        write_file(&deck, "ppt/slideLayouts/slideLayout1.xml.bak", "DECOY")?;
        write_file(&deck, "ppt/slides/slide.xml", "DECOY")?;
        write_file(&deck, "ppt/slideLayouts/slideLayout.xml", "DECOY")?;
        let before_deck = snapshot(&deck)?;
        let before_outside = snapshot(&outside)?;
        let deck_s = path_str(&deck)?;
        let output = o.script(&o.pptx_script("add_slide.py"), &[&deck_s, source], &deck)?;
        assert_refused(&output, case, 1, &["is not a slide part name"])?;
        if snapshot(&deck)? != before_deck {
            return Err(format!("case {case} mutated the package").into());
        }
        if deck.join("ppt/slides/slide2.xml").exists() {
            return Err(format!("case {case} wrote slide2.xml").into());
        }
        if snapshot(&outside)? != before_outside {
            return Err(format!("case {case} mutated outside files").into());
        }
        for decoy in [
            "ppt/slides/slide1.txt",
            "ppt/slideLayouts/slideLayout1.xml.bak",
            "ppt/slides/slide.xml",
            "ppt/slideLayouts/slideLayout.xml",
        ] {
            if fs::read_to_string(deck.join(decoy))? != "DECOY" {
                return Err(format!("case {case} touched decoy {decoy}").into());
            }
        }
        for bytes in snapshot(&deck)?.values() {
            if bytes.windows(5).any(|window| window == b"<Evil") {
                return Err(format!("case {case} injected an element").into());
            }
        }
    }
    let deck = base.join("deck-pptx");
    write_deck(&deck, &presentation, true)?;
    let deck_zip = base.join("deck.pptx");
    zip_dir(&o, &deck, &deck_zip, &base)?;
    let out_zip = base.join("out.pptx");
    let before_zip = fs::read(&deck_zip)?;
    let deck_zip_s = path_str(&deck_zip)?;
    let out_zip_s = path_str(&out_zip)?;
    let output = o.script(
        &o.pptx_script("add_slide.py"),
        &[&deck_zip_s, abs_secret.as_str(), "-o", out_zip_s.as_str()],
        &base,
    )?;
    assert_refused(&output, "pptx target", 1, &["is not a slide part name"])?;
    if out_zip.exists() {
        return Err("pptx target wrote an output file".into());
    }
    if fs::read(&deck_zip)? != before_zip {
        return Err("pptx target mutated its input".into());
    }
    let deck_potx = base.join("deck.potx");
    fs::copy(&deck_zip, &deck_potx)?;
    let potx_s = path_str(&deck_potx)?;
    let out_potx = base.join("out-potx.pptx");
    let out_potx_s = path_str(&out_potx)?;
    let before_potx = fs::read(&deck_potx)?;
    let output = o.script(
        &o.pptx_script("add_slide.py"),
        &[&potx_s, abs_secret.as_str(), "-o", out_potx_s.as_str()],
        &base,
    )?;
    assert_refused(&output, "potx target", 1, &["is not a slide part name"])?;
    if out_potx.exists() {
        return Err("potx target wrote an output file".into());
    }
    if fs::read(&deck_potx)? != before_potx {
        return Err("potx target mutated its input".into());
    }
    let escape_deck = base.join("escape-deck");
    write_deck(&escape_deck, &presentation, true)?;
    write_file(&escape_deck, "ppt/slideLayouts/evil\"name.xml", LAYOUT)?;
    let scripts_s = path_str(&o.pptx.join("scripts"))?;
    let escape_deck_s = path_str(&escape_deck)?;
    let output = o.code(ADD_SLIDE_LAYOUT_IMPORT, &[&scripts_s, &escape_deck_s], &base)?;
    assert_ok(&output, "add_slide layout target escaping")?;
    let rels_path = escape_deck.join("ppt/slides/_rels/slide2.xml.rels");
    let rels_s = path_str(&rels_path)?;
    let rels_text = fs::read_to_string(&rels_path)?;
    if rels_text.contains("<Evil") || rels_text.contains("evil\"name.xml") {
        return Err(format!("rels target was not XML-escaped: {rels_text}").into());
    }
    if !rels_text.contains("Target=\"../slideLayouts/evil&quot;name.xml\"") {
        return Err(format!("rels lacks escaped target: {rels_text}").into());
    }
    let parsed = o.code(PARSE_RELS_TARGETS, &[&rels_s], &base)?;
    assert_ok(&parsed, "rels xml parse")?;
    let targets = String::from_utf8_lossy(&parsed.stdout);
    if !targets.lines().any(|line| line == "../slideLayouts/evil\"name.xml") {
        return Err(format!("parsed rels target wrong: {targets}").into());
    }
    let part_deck = base.join("part-escape-deck");
    write_deck(&part_deck, &presentation, true)?;
    write_file(&base, "outside.xml", "<x/>")?;
    let before_part_deck = snapshot(&part_deck)?;
    let part_deck_s = path_str(&part_deck)?;
    let output = o.code(ADD_SLIDE_ESCAPE_PART_PATH, &[&scripts_s, &part_deck_s], &base)?;
    assert_ok(&output, "add_slide part path escape")?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.contains("resolves outside the package") {
        return Err(format!("add_slide part escape stderr: {}", combined(&output)).into());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !stdout.contains("[1, 1]") {
        return Err(format!("add_slide part escape codes: {}", combined(&output)).into());
    }
    if snapshot(&part_deck)? != before_part_deck {
        return Err("add_slide part escape mutated the package".into());
    }
    if part_deck.join("ppt/slides/slide2.xml").exists()
        || part_deck.join("ppt/slides/_rels/slide2.xml.rels").exists()
    {
        return Err("add_slide part escape wrote slide2 or its rels".into());
    }
    Ok(())
}

#[test]
fn add_slide_refuses_tags_target_outside_ppt_tags_without_injection() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("i4_add_slide_tags")?;
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");
    let deck = base.join("crafted");
    write_deck(&deck, &presentation, true)?;
    write_file(&deck, "ppt/slides/_rels/slide1.xml.rels", SLIDE_RELS_CRAFTED_TAGS)?;
    write_file(&deck, "ppt/tags\"/><Injected z=\"x/tag1.xml", TAGS_PART)?;
    let deck_zip = base.join("crafted.pptx");
    zip_dir(&o, &deck, &deck_zip, &base)?;
    let before = fs::read(&deck_zip)?;
    let deck_zip_s = path_str(&deck_zip)?;
    let output = o.script(&o.pptx_script("add_slide.py"), &[&deck_zip_s, "slide1.xml"], &base)?;
    assert_refused(&output, "crafted tags target", 1, &["not under ppt/tags/"])?;
    if fs::read(&deck_zip)? != before {
        return Err("crafted tags target mutated the package".into());
    }
    let scanned = o.code(ZIP_ENTRY_CONTENT_HITS, &[&deck_zip_s, "<Injected"], &base)?;
    assert_ok(&scanned, "scan package entries")?;
    let hits = String::from_utf8_lossy(&scanned.stdout);
    if hits.trim() != "0" {
        return Err(format!("injected element found in {hits} zip entries").into());
    }
    let before_dir = snapshot(&deck)?;
    let deck_dir_s = path_str(&deck)?;
    let output = o.script(&o.pptx_script("add_slide.py"), &[&deck_dir_s, "slide1.xml"], &deck)?;
    assert_refused(&output, "crafted tags target directory", 1, &["not under ppt/tags/"])?;
    if snapshot(&deck)? != before_dir {
        return Err("crafted tags target mutated the unpacked package".into());
    }

    let good = base.join("good");
    write_deck(&good, &presentation, true)?;
    write_file(&good, "ppt/slides/_rels/slide1.xml.rels", SLIDE_RELS_LEGIT_TAGS)?;
    write_file(&good, "ppt/tags/tag1.xml", TAGS_PART)?;
    let good_s = path_str(&good)?;
    let output = o.script(&o.pptx_script("add_slide.py"), &[&good_s, "slide1.xml"], &good)?;
    assert_ok(&output, "legitimate tags part")?;
    if !good.join("ppt/tags/tag2.xml").is_file() {
        return Err("legitimate tags part was not copied to tag2".into());
    }
    let rels = fs::read_to_string(good.join("ppt/slides/_rels/slide2.xml.rels"))?;
    if !rels.contains("Target=\"../tags/tag2.xml\"") {
        return Err(format!("legitimate tags rel target wrong: {rels}").into());
    }
    let ct = fs::read_to_string(good.join("[Content_Types].xml"))?;
    if !ct.contains("PartName=\"/ppt/tags/tag2.xml\"") {
        return Err(format!("legitimate tags content type wrong: {ct}").into());
    }
    Ok(())
}

#[test]
fn add_slide_refuses_xml_metacharacters_in_tags_part_names() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("i4_add_slide_tags_metachar")?;
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");
    let cases = [
        ("quote", SLIDE_RELS_TAGS_QUOTE_IN_NAME, "ppt/tags/tag\"1.xml"),
        ("angle", SLIDE_RELS_TAGS_ANGLE_IN_NAME, "ppt/tags/tag\"><Injected z=\"x1.xml"),
    ];
    for (label, rels, tags_part) in cases {
        let deck = base.join(format!("{label}-dir"));
        write_deck(&deck, &presentation, true)?;
        write_file(&deck, "ppt/slides/_rels/slide1.xml.rels", rels)?;
        write_file(&deck, tags_part, TAGS_PART)?;
        let before_dir = snapshot(&deck)?;
        let deck_dir_s = path_str(&deck)?;
        let output =
            o.script(&o.pptx_script("add_slide.py"), &[&deck_dir_s, "slide1.xml"], &deck)?;
        assert_refused(&output, label, 1, &["contains XML metacharacters"])?;
        if snapshot(&deck)? != before_dir {
            return Err(format!("{label} tags part name mutated the unpacked package").into());
        }

        let zip_deck = base.join(format!("{label}-zip"));
        write_deck(&zip_deck, &presentation, true)?;
        write_file(&zip_deck, "ppt/slides/_rels/slide1.xml.rels", rels)?;
        write_file(&zip_deck, tags_part, TAGS_PART)?;
        let pkg = base.join(format!("{label}.pptx"));
        zip_dir(&o, &zip_deck, &pkg, &base)?;
        let before = fs::read(&pkg)?;
        let pkg_s = path_str(&pkg)?;
        let output = o.script(&o.pptx_script("add_slide.py"), &[&pkg_s, "slide1.xml"], &base)?;
        assert_refused(&output, label, 1, &["contains XML metacharacters"])?;
        if fs::read(&pkg)? != before {
            return Err(format!("{label} tags part name mutated the package").into());
        }
        let scanned = o.code(ZIP_ENTRY_CONTENT_HITS, &[&pkg_s, "<Injected"], &base)?;
        assert_ok(&scanned, "scan package entries")?;
        let hits = String::from_utf8_lossy(&scanned.stdout);
        if hits.trim() != "0" {
            return Err(format!("{label} injected element found in {hits} zip entries").into());
        }
    }
    Ok(())
}

#[test]
fn add_slide_refuses_crafted_tags_after_valid_tags_without_mutating_the_package() -> TestResult<()>
{
    let o = Office::new()?;
    let base = o.work("add_slide_tags_atomic")?;
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");
    let deck = base.join("deck");
    write_deck(&deck, &presentation, true)?;
    write_file(&deck, "ppt/slides/_rels/slide1.xml.rels", SLIDE_RELS_VALID_THEN_CRAFTED_TAGS)?;
    write_file(&deck, "ppt/tags/tag1.xml", TAGS_PART)?;
    let before = snapshot(&deck)?;
    let deck_s = path_str(&deck)?;
    let output = o.script(&o.pptx_script("add_slide.py"), &[&deck_s, "slide1.xml"], &deck)?;
    assert_refused(&output, "valid then crafted tags", 1, &["contains XML metacharacters"])?;
    if snapshot(&deck)? != before {
        return Err("refused add_slide mutated the package".into());
    }
    Ok(())
}

#[test]
fn add_slide_refuses_unreadable_content_types_without_mutating_the_package() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("add_slide_content_types")?;
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");
    let truncated = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="xml" ContentType="application/xml"/>
"#;
    let self_closing = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>
"#;
    let cases = [
        ("truncated", Some(truncated), "slide1.xml", "[Content_Types].xml is unreadable"),
        (
            "truncated_layout",
            Some(truncated),
            "slideLayout1.xml",
            "[Content_Types].xml is unreadable",
        ),
        ("wrong_root", Some(WRONG_ROOT_XML), "slide1.xml", "unexpected root element <foo>"),
        (
            "self_closing",
            Some(self_closing),
            "slide1.xml",
            "[Content_Types].xml has no literal </Types> closing tag (a prefixed or self-closing root cannot take the new override)",
        ),
        ("missing", None, "slide1.xml", "not found - is this an unpacked PPTX?"),
        ("missing_layout", None, "slideLayout1.xml", "not found - is this an unpacked PPTX?"),
    ];
    for (name, content_types, source, needle) in cases {
        let deck = base.join(format!("deck-{name}"));
        write_deck(&deck, &presentation, true)?;
        let needle = if let Some(content_types) = content_types {
            write_file(&deck, "[Content_Types].xml", content_types)?;
            needle.to_owned()
        } else {
            let content_types_path = deck.join("[Content_Types].xml");
            fs::remove_file(&content_types_path)?;
            format!("{} not found - is this an unpacked PPTX?", path_str(&content_types_path)?)
        };
        let before = snapshot(&deck)?;
        let deck_s = path_str(&deck)?;
        let output = o.script(&o.pptx_script("add_slide.py"), &[&deck_s, source], &deck)?;
        assert_refused(&output, name, 1, &[&needle])?;
        if snapshot(&deck)? != before {
            return Err(format!("case {name} mutated the package").into());
        }
        if deck.join("ppt/slides/slide2.xml").exists()
            || deck.join("ppt/slides/_rels/slide2.xml.rels").exists()
        {
            return Err(format!("case {name} wrote slide2").into());
        }
    }

    let tags_deck = base.join("deck-tags");
    write_deck(&tags_deck, &presentation, true)?;
    write_file(&tags_deck, "[Content_Types].xml", truncated)?;
    write_file(&tags_deck, "ppt/slides/_rels/slide1.xml.rels", SLIDE_RELS_LEGIT_TAGS)?;
    write_file(&tags_deck, "ppt/tags/tag1.xml", TAGS_PART)?;
    let before_tags = snapshot(&tags_deck)?;
    let tags_deck_s = path_str(&tags_deck)?;
    let output =
        o.script(&o.pptx_script("add_slide.py"), &[&tags_deck_s, "slide1.xml"], &tags_deck)?;
    assert_refused(
        &output,
        "truncated content types with tags",
        1,
        &["[Content_Types].xml is unreadable"],
    )?;
    if snapshot(&tags_deck)? != before_tags {
        return Err("truncated content types with tags mutated the package".into());
    }
    if tags_deck.join("ppt/tags/tag2.xml").exists() {
        return Err("truncated content types with tags copied tag2.xml".into());
    }

    let pkg_deck = base.join("deck-pptx");
    write_deck(&pkg_deck, &presentation, true)?;
    write_file(&pkg_deck, "[Content_Types].xml", truncated)?;
    let pkg = base.join("deck.pptx");
    zip_dir(&o, &pkg_deck, &pkg, &base)?;
    let before_pkg = fs::read(&pkg)?;
    let pkg_s = path_str(&pkg)?;
    let output = o.script(&o.pptx_script("add_slide.py"), &[&pkg_s, "slide1.xml"], &base)?;
    assert_refused(
        &output,
        "truncated content types pptx",
        1,
        &["[Content_Types].xml is unreadable"],
    )?;
    if fs::read(&pkg)? != before_pkg {
        return Err("truncated content types pptx mutated the package".into());
    }
    Ok(())
}

#[test]
fn add_slide_refuses_uneditable_presentation_rels_without_mutating_the_package() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("add_slide_pres_rels")?;
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");
    let truncated = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>
"#;
    let cases = [
        (
            "prefixed",
            Some(PRES_RELS_PREFIXED),
            "ppt/_rels/presentation.xml.rels has no literal </Relationships> closing tag (a prefixed or self-closing root cannot take the new relationship)",
        ),
        (
            "wrong_root",
            Some(WRONG_ROOT_XML),
            "ppt/_rels/presentation.xml.rels has unexpected root element <foo>",
        ),
        ("truncated", Some(truncated), "ppt/_rels/presentation.xml.rels is unreadable"),
        ("missing", None, "ppt/_rels/presentation.xml.rels not found - is this an unpacked PPTX?"),
    ];
    for (name, pres_rels, needle) in cases {
        for source in ["slide1.xml", "slideLayout1.xml"] {
            let deck = base.join(format!("deck-{name}-{source}"));
            write_deck(&deck, &presentation, true)?;
            if let Some(pres_rels) = pres_rels {
                write_file(&deck, "ppt/_rels/presentation.xml.rels", pres_rels)?;
            } else {
                fs::remove_file(deck.join("ppt/_rels/presentation.xml.rels"))?;
            }
            let before = snapshot(&deck)?;
            let deck_s = path_str(&deck)?;
            let output = o.script(&o.pptx_script("add_slide.py"), &[&deck_s, source], &deck)?;
            assert_refused(&output, &format!("{name} {source}"), 1, &[needle])?;
            if snapshot(&deck)? != before {
                return Err(format!("case {name} {source} mutated the package").into());
            }
            if deck.join("ppt/slides/slide2.xml").exists()
                || deck.join("ppt/slides/_rels/slide2.xml.rels").exists()
            {
                return Err(format!("case {name} {source} wrote slide2").into());
            }
        }
    }
    let tagged = base.join("deck-prefixed-tags");
    write_deck(&tagged, &presentation, true)?;
    write_file(&tagged, "ppt/_rels/presentation.xml.rels", PRES_RELS_PREFIXED)?;
    write_file(&tagged, "ppt/slides/_rels/slide1.xml.rels", SLIDE_RELS_LEGIT_TAGS)?;
    write_file(&tagged, "ppt/tags/tag1.xml", TAGS_PART)?;
    let before_tagged = snapshot(&tagged)?;
    let tagged_s = path_str(&tagged)?;
    let output = o.script(&o.pptx_script("add_slide.py"), &[&tagged_s, "slide1.xml"], &tagged)?;
    assert_refused(
        &output,
        "prefixed with tags",
        1,
        &[
            "ppt/_rels/presentation.xml.rels has no literal </Relationships> closing tag (a prefixed or self-closing root cannot take the new relationship)",
        ],
    )?;
    if snapshot(&tagged)? != before_tagged {
        return Err("prefixed presentation rels with tags mutated the package".into());
    }
    if tagged.join("ppt/tags/tag2.xml").exists() {
        return Err("prefixed presentation rels copied tag2.xml".into());
    }
    Ok(())
}

#[test]
fn add_slide_refuses_unreadable_slide_lists_for_slides_on_disk() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("m20_add_slide")?;
    let ambiguous = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:r2="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst>
  <p:sldIdLst><p:sldId id="256" r:id="rId2"/></p:sldIdLst>
  <p:sldSz r2:id="probe" cx="9144000" cy="6858000"/>
  <p:notesSz cx="6858000" cy="9144000"/>
</p:presentation>
"#;
    let cases = [
        ("empty", presentation_default("<sldIdLst/>"), "presentation.xml has no readable sldIdLst"),
        (
            "empty_rid",
            presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"\"/></sldIdLst>"),
            "presentation.xml has no readable sldIdLst",
        ),
        (
            "missing_rid",
            presentation_default("<sldIdLst><sldId id=\"256\"/></sldIdLst>"),
            "presentation.xml has no readable sldIdLst",
        ),
        (
            "mixed",
            presentation_default(
                "<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/><sldId id=\"257\"/></sldIdLst>",
            ),
            "presentation.xml has no readable sldIdLst",
        ),
        (
            "duplicate_list",
            presentation_default(
                "<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst><sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>",
            ),
            "presentation.xml has no readable sldIdLst",
        ),
        (
            "nested_duplicate",
            presentation_default(
                "<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/><sldIdLst><sldId id=\"257\" r:id=\"rId9\"/></sldIdLst></sldIdLst>",
            ),
            "presentation.xml has no readable sldIdLst",
        ),
        ("missing_list", presentation_default(""), "presentation.xml has no readable sldIdLst"),
        ("malformed", "<p:presentation".to_owned(), "presentation.xml is unreadable"),
        ("dtd_entity", presentation_dtd(), "presentation.xml is unreadable"),
        ("ambiguous", ambiguous.to_owned(), "ambiguous relationship namespace prefixes"),
        ("missing_presentation", String::new(), "is this an unpacked PPTX?"),
    ];
    for (index, (name, presentation, needle)) in cases.iter().enumerate() {
        let deck = base.join(format!("deck-{index}-{name}"));
        write_deck(&deck, presentation, true)?;
        if *name == "missing_presentation" {
            fs::remove_file(deck.join("ppt/presentation.xml"))?;
        }
        let before = snapshot(&deck)?;
        let deck_s = path_str(&deck)?;
        let output =
            o.script(&o.pptx_script("add_slide.py"), &[&deck_s, "slideLayout1.xml"], &deck)?;
        assert_refused(&output, name, 1, &[needle])?;
        if snapshot(&deck)? != before {
            return Err(format!("case {name} mutated the package").into());
        }
    }
    Ok(())
}

#[test]
fn add_slide_refuses_malformed_namespace_bindings() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("add_slide_namespaces")?;
    let ambiguous = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:q="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:sldMasterIdLst/>
  <p:sldIdLst/>
  <q:sldIdLst/>
  <p:sldSz cx="9144000" cy="6858000"/>
  <p:notesSz cx="6858000" cy="9144000"/>
</p:presentation>
"#;
    let unbound = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:sldMasterIdLst/>
  <p:sldIdLst/>
  <p:sldSz cx="9144000" cy="6858000"/>
  <p:notesSz cx="6858000" cy="9144000"/>
</p:presentation>
"#;
    let scoped = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:sldMasterIdLst/>
  <p:sldIdLst><p:sldId id="256" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:id="rId2"/></p:sldIdLst>
  <p:sldSz cx="9144000" cy="6858000"/>
  <p:notesSz cx="6858000" cy="9144000"/>
</p:presentation>
"#;
    let cases = [
        (
            "ambiguous_presentationml",
            ambiguous,
            false,
            "ambiguous presentationml namespace prefixes",
        ),
        (
            "unbound_namespaces",
            unbound,
            false,
            "does not bind the presentationml and relationships namespaces",
        ),
        (
            "relationships_prefix_out_of_scope",
            scoped,
            true,
            "does not keep the relationships namespace prefix in scope for the slide list",
        ),
    ];
    for (name, presentation, with_slide, needle) in &cases {
        let deck = base.join(format!("deck-{name}"));
        write_deck(&deck, presentation, *with_slide)?;
        let before = snapshot(&deck)?;
        let deck_s = path_str(&deck)?;
        let output =
            o.script(&o.pptx_script("add_slide.py"), &[&deck_s, "slideLayout1.xml"], &deck)?;
        assert_refused(&output, name, 1, &[*needle])?;
        if snapshot(&deck)? != before {
            return Err(format!("case {name} mutated the package").into());
        }
    }
    Ok(())
}

#[test]
fn clean_refuses_unreadable_slide_lists_and_deletes_nothing() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("m20_clean")?;
    let cases = [
        ("empty", presentation_default("<sldIdLst/>")),
        ("empty_rid", presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"\"/></sldIdLst>")),
        ("missing_rid", presentation_default("<sldIdLst><sldId id=\"256\"/></sldIdLst>")),
        (
            "mixed",
            presentation_default(
                "<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/><sldId id=\"257\"/></sldIdLst>",
            ),
        ),
        (
            "duplicate_list",
            presentation_default(
                "<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst><sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>",
            ),
        ),
        (
            "nested_duplicate",
            presentation_default(
                "<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/><sldIdLst><sldId id=\"257\" r:id=\"rId9\"/></sldIdLst></sldIdLst>",
            ),
        ),
        ("missing_list", presentation_default("")),
        ("malformed", "<p:presentation".to_owned()),
        ("dtd_entity", presentation_dtd()),
        ("missing_presentation", String::new()),
        (
            "zero_match",
            presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>"),
        ),
    ];
    for (index, (name, presentation)) in cases.iter().enumerate() {
        let deck = base.join(format!("deck-{index}-{name}"));
        write_deck(&deck, presentation, true)?;
        match *name {
            "missing_presentation" => {
                fs::remove_file(deck.join("ppt/presentation.xml"))?;
            }
            "zero_match" => {
                write_file(&deck, "ppt/_rels/presentation.xml.rels", PRES_RELS_SLIDE9)?;
            }
            _ => {}
        }
        let before = snapshot(&deck)?;
        let deck_s = path_str(&deck)?;
        let output = o.script(&o.pptx_script("clean.py"), &[&deck_s], &deck)?;
        let needles: &[&str] = if *name == "zero_match" {
            &[
                "sldIdLst lists 1 slide(s)",
                "Refusing to delete them all - this is a parse failure, not an empty deck.",
                "Nothing was deleted.",
            ]
        } else {
            &["presentation.xml is missing, unreadable, or has no sldIdLst", "Nothing was deleted."]
        };
        assert_refused(&output, name, 1, needles)?;
        if snapshot(&deck)? != before {
            return Err(format!("case {name} mutated the package").into());
        }
    }
    Ok(())
}

#[test]
fn add_slide_refuses_symlinked_package() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("i3_add_slide")?;
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");
    for (index, case) in ["slides_dir", "presentation", "source_slide"].iter().enumerate() {
        let case_dir = base.join(format!("case-{index}-{case}"));
        let deck = case_dir.join("deck");
        let outside = case_dir.join("outside");
        fs::create_dir_all(&outside)?;
        write_deck(&deck, &presentation, true)?;
        write_file(&outside, "slide1.xml", SLIDE)?;
        match *case {
            "slides_dir" => {
                let moved = outside.join("slides");
                fs::rename(deck.join("ppt/slides"), &moved)?;
                symlink(&moved, deck.join("ppt/slides"))?;
            }
            "presentation" => {
                let moved = outside.join("presentation.xml");
                fs::rename(deck.join("ppt/presentation.xml"), &moved)?;
                symlink(&moved, deck.join("ppt/presentation.xml"))?;
            }
            "source_slide" => {
                let moved = outside.join("source-slide.xml");
                fs::rename(deck.join("ppt/slides/slide1.xml"), &moved)?;
                symlink(&moved, deck.join("ppt/slides/slide1.xml"))?;
            }
            _ => return Err("unknown case".into()),
        }
        let before_deck = snapshot(&deck)?;
        let before_outside = snapshot(&outside)?;
        let deck_s = path_str(&deck)?;
        let output =
            o.script(&o.pptx_script("add_slide.py"), &[&deck_s, "slide1.xml"], &case_dir)?;
        let symlink_path = match *case {
            "slides_dir" => "ppt/slides",
            "presentation" => "ppt/presentation.xml",
            "source_slide" => "ppt/slides/slide1.xml",
            _ => return Err("unknown case".into()),
        };
        assert_refused(&output, case, 1, &["Error: package contains a symlink:", symlink_path])?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_stderr_line(&stderr, &format!("Error: package contains a symlink: {symlink_path}"))?;
        if snapshot(&deck)? != before_deck || snapshot(&outside)? != before_outside {
            return Err(format!("case {case} mutated files").into());
        }
    }
    Ok(())
}

#[test]
fn clean_refuses_symlinked_package() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("i3_clean")?;
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");
    for (index, case) in
        ["media_dir", "trash_dir", "rels_file", "theme_link", "dangling_link", "control_name"]
            .iter()
            .enumerate()
    {
        let case_dir = base.join(format!("case-{index}-{case}"));
        let deck = case_dir.join("deck");
        let outside = case_dir.join("outside");
        fs::create_dir_all(&outside)?;
        write_deck(&deck, &presentation, true)?;
        write_file(&outside, "victim.txt", "KEEP ME")?;
        match *case {
            "media_dir" => symlink(&outside, deck.join("ppt/media"))?,
            "trash_dir" => symlink(&outside, deck.join("[trash]"))?,
            "rels_file" => {
                write_file(&outside, "slide1.xml.rels", SLIDE_RELS)?;
                let link = deck.join("ppt/slides/_rels/slide1.xml.rels");
                fs::remove_file(&link)?;
                symlink(outside.join("slide1.xml.rels"), &link)?;
            }
            "theme_link" => {
                write_file(&outside, "theme.xml", "<theme/>")?;
                fs::create_dir_all(deck.join("ppt/theme"))?;
                symlink(outside.join("theme.xml"), deck.join("ppt/theme/link.xml"))?;
            }
            "dangling_link" => {
                fs::create_dir_all(deck.join("docProps"))?;
                symlink(outside.join("missing.xml"), deck.join("docProps/link.xml"))?;
            }
            "control_name" => {
                symlink(outside.join("victim.txt"), deck.join("evil\n\x1b[31mError.txt"))?;
            }
            _ => return Err("unknown case".into()),
        }
        let before_deck = snapshot(&deck)?;
        let before_outside = snapshot(&outside)?;
        let deck_s = path_str(&deck)?;
        let output = o.script(&o.pptx_script("clean.py"), &[&deck_s], &case_dir)?;
        let symlink_path = match *case {
            "media_dir" => "ppt/media",
            "trash_dir" => "[trash]",
            "rels_file" => "ppt/slides/_rels/slide1.xml.rels",
            "theme_link" => "ppt/theme/link.xml",
            "dangling_link" => "docProps/link.xml",
            "control_name" => "evil\\n\\x1b[31mError.txt",
            _ => return Err("unknown case".into()),
        };
        if *case == "control_name" {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let lines: Vec<&str> = stderr.lines().collect();
            if output.stderr.contains(&0x1b) {
                return Err(format!("case {case} emitted a raw ESC byte: {stderr:?}").into());
            }
            if lines
                != [
                    "Error: package contains a symlink: evil\\n\\x1b[31mError.txt",
                    "Nothing was deleted.",
                ]
            {
                return Err(format!(
                    "case {case} stderr did not sanitise the symlink name: {stderr:?}"
                )
                .into());
            }
        }
        assert_refused(
            &output,
            case,
            1,
            &["Error: package contains a symlink:", symlink_path, "Nothing was deleted."],
        )?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_stderr_line(&stderr, &format!("Error: package contains a symlink: {symlink_path}"))?;
        assert_stderr_line(&stderr, "Nothing was deleted.")?;
        if snapshot(&deck)? != before_deck || snapshot(&outside)? != before_outside {
            return Err(format!("case {case} mutated files").into());
        }
    }
    Ok(())
}

#[test]
fn comment_refuses_symlinked_package() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("i3_comment")?;
    for (index, case) in ["comments_file", "document_rels"].iter().enumerate() {
        let case_dir = base.join(format!("case-{index}-{case}"));
        let doc = case_dir.join("doc");
        let outside = case_dir.join("outside");
        fs::create_dir_all(&outside)?;
        write_docx(&doc)?;
        match *case {
            "comments_file" => {
                write_file(
                    &outside,
                    "comments.xml",
                    r#"<?xml version="1.0" encoding="UTF-8"?><w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"></w:comments>"#,
                )?;
                symlink(outside.join("comments.xml"), doc.join("word/comments.xml"))?;
            }
            "document_rels" => {
                write_file(&outside, "document.xml.rels", DOC_RELS)?;
                let link = doc.join("word/_rels/document.xml.rels");
                fs::remove_file(&link)?;
                symlink(outside.join("document.xml.rels"), &link)?;
            }
            _ => return Err("unknown case".into()),
        }
        let before_doc = snapshot(&doc)?;
        let before_outside = snapshot(&outside)?;
        let doc_s = path_str(&doc)?;
        let output = o.script(&o.docx_script("comment.py"), &[&doc_s, "injected"], &case_dir)?;
        let symlink_path = match *case {
            "comments_file" => "word/comments.xml",
            "document_rels" => "word/_rels/document.xml.rels",
            _ => return Err("unknown case".into()),
        };
        assert_refused(&output, case, 1, &["Error: package contains a symlink:", symlink_path])?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_stderr_line(&stderr, &format!("Error: package contains a symlink: {symlink_path}"))?;
        if snapshot(&doc)? != before_doc || snapshot(&outside)? != before_outside {
            return Err(format!("case {case} mutated files").into());
        }
    }
    Ok(())
}

#[test]
fn merge_runs_refuses_symlinked_package() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("i3_merge_runs")?;
    let doc = base.join("doc");
    let outside = base.join("outside");
    fs::create_dir_all(&outside)?;
    write_docx(&doc)?;
    write_file(&outside, "document.xml", DOCUMENT)?;
    let link = doc.join("word/document.xml");
    fs::remove_file(&link)?;
    symlink(outside.join("document.xml"), &link)?;
    let before_doc = snapshot(&doc)?;
    let before_outside = snapshot(&outside)?;
    let doc_s = path_str(&doc)?;
    let output = o.script(&o.docx_script("merge_runs.py"), &[&doc_s], &base)?;
    assert_refused(
        &output,
        "merge_runs",
        1,
        &["Error: package contains a symlink: word/document.xml"],
    )?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_stderr_line(&stderr, "Error: package contains a symlink: word/document.xml")?;
    if snapshot(&doc)? != before_doc || snapshot(&outside)? != before_outside {
        return Err("merge_runs mutated files".into());
    }
    Ok(())
}

#[test]
fn validate_refuses_symlinked_package_without_lxml() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("i3_validate")?;
    let doc = base.join("doc.docx");
    let outside = base.join("outside");
    fs::create_dir_all(&outside)?;
    write_docx(&doc)?;
    write_file(&outside, "document.xml", PADDED_DOCUMENT)?;
    let link = doc.join("word/document.xml");
    fs::remove_file(&link)?;
    symlink(outside.join("document.xml"), &link)?;
    let before_doc = snapshot(&doc)?;
    let before_outside = snapshot(&outside)?;
    let doc_s = path_str(&doc)?;
    let output = o.script(&o.validate_script(), &[&doc_s, "--auto-repair"], &base)?;
    if output.status.code() != Some(2) {
        return Err(format!("validate must exit 2 on refusal: {}", combined(&output)).into());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_stderr_line(&stderr, "Error: package contains a symlink: word/document.xml")?;
    assert_stderr_clean_error(&output, "validate docx symlink")?;
    if snapshot(&doc)? != before_doc || snapshot(&outside)? != before_outside {
        return Err("validate mutated files".into());
    }

    let xlsx = base.join("book.xlsx");
    write_file(
        &xlsx,
        "[Content_Types].xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
    )?;
    write_file(
        &xlsx,
        "xl/workbook.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"/>"#,
    )?;
    let xlsx_s = path_str(&xlsx)?;
    let output = o.script(&o.validate_script(), &[&xlsx_s], &base)?;
    assert_ok(&output, "validate clean xlsx")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !stdout.contains("No XSD schema validation is performed for xlsx-family files") {
        return Err(format!("validate xlsx message wrong: {}", combined(&output)).into());
    }
    let xlsx_outside = base.join("xlsx_outside");
    write_file(&xlsx_outside, "link.xml", "<link/>")?;
    symlink(xlsx_outside.join("link.xml"), xlsx.join("xl/link.xml"))?;
    let before_xlsx = snapshot(&xlsx)?;
    let before_xlsx_outside = snapshot(&xlsx_outside)?;
    let output = o.script(&o.validate_script(), &[&xlsx_s], &base)?;
    if output.status.code() != Some(2) {
        return Err(format!("validate xlsx symlink must exit 2: {}", combined(&output)).into());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_stderr_line(&stderr, "Error: package contains a symlink: xl/link.xml")?;
    assert_stderr_clean_error(&output, "validate xlsx symlink")?;
    if snapshot(&xlsx)? != before_xlsx || snapshot(&xlsx_outside)? != before_xlsx_outside {
        return Err("validate xlsx mutated files".into());
    }

    let pptx_dir = base.join("deck.pptx");
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");
    write_deck(&pptx_dir, &presentation, true)?;
    let moved = outside.join("presentation.xml");
    fs::rename(pptx_dir.join("ppt/presentation.xml"), &moved)?;
    symlink(&moved, pptx_dir.join("ppt/presentation.xml"))?;
    let before_pptx = snapshot(&pptx_dir)?;
    let before_outside_pptx = snapshot(&outside)?;
    let pptx_s = path_str(&pptx_dir)?;
    let output = o.script(&o.validate_script(), &[&pptx_s], &base)?;
    if output.status.code() != Some(2) {
        return Err(format!("validate pptx symlink must exit 2: {}", combined(&output)).into());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_stderr_line(&stderr, "Error: package contains a symlink: ppt/presentation.xml")?;
    assert_stderr_clean_error(&output, "validate pptx symlink")?;
    if snapshot(&pptx_dir)? != before_pptx || snapshot(&outside)? != before_outside_pptx {
        return Err("validate pptx mutated files".into());
    }
    Ok(())
}

#[test]
fn thumbnail_slide_info_reads_and_refuses_unreadable_lists_without_pillow() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("thumbnail")?;
    let scripts = path_str(&o.pptx.join("scripts"))?;
    let listed_default =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");
    let listed_prefixed =
        presentation_prefixed("<pm:sldIdLst><pm:sldId id=\"256\" rel:id=\"rId2\"/></pm:sldIdLst>");
    for (index, (name, presentation)) in
        [("default", listed_default.as_str()), ("prefixed", listed_prefixed.as_str())]
            .iter()
            .enumerate()
    {
        let dir = base.join(format!("deck-{index}-{name}"));
        write_deck(&dir, presentation, true)?;
        let zip = base.join(format!("deck-{index}-{name}.pptx"));
        zip_dir(&o, &dir, &zip, &base)?;
        let zip_s = path_str(&zip)?;
        let output = o.code(THUMBNAIL_INFO, &[&scripts, &zip_s], &base)?;
        assert_ok(&output, name)?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        if stdout.trim() != "[{\"hidden\": false, \"name\": \"slide1.xml\"}]" {
            return Err(format!("{name} slide info wrong: {stdout}").into());
        }
    }
    let hidden_slide = SLIDE.replacen("<p:sld ", "<p:sld show=\"0\" ", 1);
    let hidden_dir = base.join("deck-hidden");
    write_deck(&hidden_dir, &listed_default, true)?;
    write_file(&hidden_dir, "ppt/slides/slide1.xml", &hidden_slide)?;
    let hidden_zip = base.join("deck-hidden.pptx");
    zip_dir(&o, &hidden_dir, &hidden_zip, &base)?;
    let hidden_zip_s = path_str(&hidden_zip)?;
    let output = o.code(THUMBNAIL_INFO, &[&scripts, &hidden_zip_s], &base)?;
    assert_ok(&output, "hidden slide")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if stdout.trim() != "[{\"hidden\": true, \"name\": \"slide1.xml\"}]" {
        return Err(format!("hidden slide info wrong: {stdout}").into());
    }
    let empty_dir = base.join("deck-empty");
    write_deck(&empty_dir, &presentation_default("<sldIdLst/>"), false)?;
    let empty_zip = base.join("deck-empty.pptx");
    zip_dir(&o, &empty_dir, &empty_zip, &base)?;
    let empty_zip_s = path_str(&empty_zip)?;
    let output = o.code(THUMBNAIL_INFO, &[&scripts, &empty_zip_s], &base)?;
    assert_ok(&output, "empty deck")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if stdout.trim() != "[]" {
        return Err(format!("empty deck info wrong: {stdout}").into());
    }
    let refusal_cases = [
        ("malformed", "<p:presentation".to_owned(), "presentation.xml is unreadable"),
        ("dtd_entity", presentation_dtd(), "presentation.xml is unreadable"),
        ("empty", presentation_default("<sldIdLst/>"), "presentation.xml has no readable sldIdLst"),
        (
            "empty_rid",
            presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"\"/></sldIdLst>"),
            "presentation.xml has no readable sldIdLst",
        ),
        ("missing_list", presentation_default(""), "presentation.xml has no readable sldIdLst"),
        (
            "missing_rid",
            presentation_default("<sldIdLst><sldId id=\"256\"/></sldIdLst>"),
            "presentation.xml has no readable sldIdLst",
        ),
        (
            "mixed",
            presentation_default(
                "<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/><sldId id=\"257\"/></sldIdLst>",
            ),
            "presentation.xml has no readable sldIdLst",
        ),
        (
            "duplicate_list",
            presentation_default(
                "<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst><sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>",
            ),
            "presentation.xml has no readable sldIdLst",
        ),
        (
            "nested_duplicate",
            presentation_default(
                "<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/><sldIdLst><sldId id=\"257\" r:id=\"rId9\"/></sldIdLst></sldIdLst>",
            ),
            "presentation.xml has no readable sldIdLst",
        ),
        (
            "zero_match",
            presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId99\"/></sldIdLst>"),
            "sldIdLst lists 1 slide(s)",
        ),
    ];
    for (index, (name, presentation, needle)) in refusal_cases.iter().enumerate() {
        let dir = base.join(format!("refuse-{index}-{name}"));
        write_deck(&dir, presentation, true)?;
        let zip = base.join(format!("refuse-{index}-{name}.pptx"));
        zip_dir(&o, &dir, &zip, &base)?;
        let zip_s = path_str(&zip)?;
        let output = o.code(THUMBNAIL_INFO, &[&scripts, &zip_s], &base)?;
        if output.status.code() != Some(3) {
            return Err(format!("thumbnail {name} must exit 3: {}", combined(&output)).into());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !stdout.contains("REFUSED:") || !stdout.contains("parse failure, not an empty deck") {
            return Err(format!("thumbnail {name} refusal text: {stdout}").into());
        }
        if !stdout.contains(*needle) {
            return Err(format!("thumbnail {name} refusal text lacks {needle:?}: {stdout}").into());
        }
    }
    Ok(())
}

#[test]
fn add_slide_duplicates_and_instantiates_on_default_and_prefixed_decks() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("add_slide_valid")?;
    let default_list = "<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>";
    let prefixed_list = "<pm:sldIdLst><pm:sldId id=\"256\" rel:id=\"rId2\"/></pm:sldIdLst>";
    let variants = [
        ("default", presentation_default(default_list), "<sldId id=\"257\" r:id=\"rId4\"/>"),
        (
            "prefixed",
            presentation_prefixed(prefixed_list),
            "<pm:sldId id=\"257\" rel:id=\"rId4\"/>",
        ),
    ];
    for (index, (name, presentation, entry)) in variants.iter().enumerate() {
        for source in ["slide1.xml", "slideLayout1.xml"] {
            let deck = base.join(format!("{index}-{name}-{source}"));
            write_deck(&deck, presentation, true)?;
            let deck_s = path_str(&deck)?;
            let output = o.script(&o.pptx_script("add_slide.py"), &[&deck_s, source], &deck)?;
            assert_ok(&output, &format!("{name} {source}"))?;
            let slide2 = deck.join("ppt/slides/slide2.xml");
            let rels = deck.join("ppt/slides/_rels/slide2.xml.rels");
            if !slide2.exists() || !rels.exists() {
                return Err(format!("{name} {source} did not write slide2").into());
            }
            if source == "slide1.xml" {
                if fs::read(&slide2)? != fs::read(deck.join("ppt/slides/slide1.xml"))? {
                    return Err(format!("{name} {source} slide2 bytes differ from slide1").into());
                }
            } else {
                let slide2_text = fs::read_to_string(&slide2)?;
                let compact: String = slide2_text.chars().filter(|c| !c.is_whitespace()).collect();
                if !compact.contains("<p:cSld><p:spTree>") {
                    return Err(
                        format!("{name} {source} slide2 is not minimal: {slide2_text}").into()
                    );
                }
            }
            let rels_text = fs::read_to_string(&rels)?;
            if !rels_text.contains("Target=\"../slideLayouts/slideLayout1.xml\"") {
                return Err(format!("{name} {source} rels target: {rels_text}").into());
            }
            let pres = fs::read_to_string(deck.join("ppt/presentation.xml"))?;
            if !pres.contains(entry) {
                return Err(format!("{name} {source} missing {entry}: {pres}").into());
            }
            let ct = fs::read_to_string(deck.join("[Content_Types].xml"))?;
            if !ct.contains("PartName=\"/ppt/slides/slide2.xml\"") {
                return Err(format!("{name} {source} content types: {ct}").into());
            }
            assert_presentation_slide_relationship(
                &deck,
                "rId4",
                "slides/slide2.xml",
                &format!("{name} {source}"),
            )?;
        }
    }
    let deck = base.join("after-deck");
    let two_list =
        "<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/><sldId id=\"257\" r:id=\"rId4\"/></sldIdLst>";
    let commented = "<!-- <sldIdLst><sldId id=\"999\" r:id=\"rId3\"/></sldIdLst> --><sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>";
    let commented_deck = base.join("commented-deck");
    write_deck(&commented_deck, &presentation_default(commented), true)?;
    let commented_s = path_str(&commented_deck)?;
    let output =
        o.script(&o.pptx_script("add_slide.py"), &[&commented_s, "slide1.xml"], &commented_deck)?;
    assert_ok(&output, "commented presentation")?;
    let pres = fs::read_to_string(commented_deck.join("ppt/presentation.xml"))?;
    if !pres.contains("<sldId id=\"257\" r:id=\"rId4\"/>") || !pres.contains("<!-- <sldIdLst>") {
        return Err(format!("comment masking mishandled: {pres}").into());
    }
    assert_presentation_slide_relationship(
        &commented_deck,
        "rId4",
        "slides/slide2.xml",
        "commented",
    )?;
    write_deck(&deck, &presentation_default(two_list), true)?;
    add_second_slide(&deck)?;
    let deck_s = path_str(&deck)?;
    let output = o.script(
        &o.pptx_script("add_slide.py"),
        &[&deck_s, "slide1.xml", "--after", "slide1.xml"],
        &deck,
    )?;
    assert_ok(&output, "--after")?;
    assert_presentation_slide_relationship(&deck, "rId5", "slides/slide3.xml", "--after")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !stdout.contains("at position 2 of 3") {
        return Err(format!("--after position: {stdout}").into());
    }
    let pres = fs::read_to_string(deck.join("ppt/presentation.xml"))?;
    let first = pres.find("id=\"256\"").ok_or("slide1 entry")?;
    let new_entry = pres.find("id=\"258\"").ok_or("new entry")?;
    let second = pres.find("id=\"257\"").ok_or("slide2 entry")?;
    if !(first < new_entry && new_entry < second) {
        return Err(format!("--after order wrong: {pres}").into());
    }
    Ok(())
}

#[test]
fn add_slide_creates_first_slide_on_a_genuine_empty_deck() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("empty_deck")?;
    let cases = [
        ("empty_list", presentation_default("<sldIdLst/>")),
        ("missing_list", presentation_default("")),
    ];
    for (index, (name, presentation)) in cases.iter().enumerate() {
        let deck = base.join(format!("deck-{index}-{name}"));
        write_deck(&deck, presentation, false)?;
        let deck_s = path_str(&deck)?;
        let output =
            o.script(&o.pptx_script("add_slide.py"), &[&deck_s, "slideLayout1.xml"], &deck)?;
        assert_ok(&output, name)?;
        if !deck.join("ppt/slides/slide1.xml").exists() {
            return Err(format!("{name} did not create slide1.xml").into());
        }
        let pres = fs::read_to_string(deck.join("ppt/presentation.xml"))?;
        if !pres.contains("<sldId id=\"256\" r:id=\"rId4\"/>") {
            return Err(format!("{name} presentation missing new sldId: {pres}").into());
        }
        let master_end = pres.find("</sldMasterIdLst>").ok_or("master list end")?;
        let list_start = pres.find("<sldIdLst").ok_or("sldIdLst start")?;
        if list_start <= master_end {
            return Err(
                format!("{name} sldIdLst does not begin after sldMasterIdLst: {pres}").into()
            );
        }
        let ct = fs::read_to_string(deck.join("[Content_Types].xml"))?;
        if !ct.contains("PartName=\"/ppt/slides/slide1.xml\"") {
            return Err(format!("{name} content types missing slide1: {ct}").into());
        }
        let pres_rels = fs::read_to_string(deck.join("ppt/_rels/presentation.xml.rels"))?;
        if !pres_rels.contains("Id=\"rId4\"") || !pres_rels.contains("Target=\"slides/slide1.xml\"")
        {
            return Err(format!("{name} presentation rels missing slide1: {pres_rels}").into());
        }
        let slide_rels_path = deck.join("ppt/slides/_rels/slide1.xml.rels");
        if !slide_rels_path.exists() {
            return Err(format!("{name} did not create slide1.xml.rels").into());
        }
        let slide_rels = fs::read_to_string(&slide_rels_path)?;
        if !slide_rels.contains("Target=\"../slideLayouts/slideLayout1.xml\"") {
            return Err(format!("{name} slide1 rels target wrong: {slide_rels}").into());
        }
    }
    Ok(())
}

#[test]
fn symlinked_root_path_is_accepted() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("symlink_root")?;
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");
    let deck = base.join("deck");
    write_deck(&deck, &presentation, true)?;
    let link = base.join("link");
    symlink(&deck, &link)?;
    let link_s = path_str(&link)?;
    let output = o.script(&o.pptx_script("clean.py"), &[&link_s], &base)?;
    assert_ok(&output, "clean through symlinked root")?;
    let output = o.script(&o.pptx_script("add_slide.py"), &[&link_s, "slide1.xml"], &base)?;
    assert_ok(&output, "add_slide through symlinked root")?;
    if !deck.join("ppt/slides/slide2.xml").exists() {
        return Err("add_slide through symlink root did not write slide2".into());
    }
    let doc = base.join("doc");
    write_docx(&doc)?;
    let doc_link = base.join("doc-link");
    symlink(&doc, &doc_link)?;
    let doc_link_s = path_str(&doc_link)?;
    let output = o.script(&o.docx_script("comment.py"), &[&doc_link_s, "linked"], &base)?;
    assert_ok(&output, "comment through symlinked root")?;
    if !doc.join("word/comments.xml").is_file() {
        return Err("comment through symlinked root did not write comments.xml".into());
    }
    let output = o.script(&o.docx_script("merge_runs.py"), &[&doc_link_s], &base)?;
    assert_ok(&output, "merge_runs through symlinked root")?;
    if !String::from_utf8_lossy(&output.stdout).contains("Merged 1 runs") {
        return Err(format!("merge_runs through symlink summary: {}", combined(&output)).into());
    }
    let xlsx = base.join("xlsx");
    write_file(
        &xlsx,
        "[Content_Types].xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
    )?;
    let xlsx_link = base.join("book.xlsx");
    symlink(&xlsx, &xlsx_link)?;
    let xlsx_link_s = path_str(&xlsx_link)?;
    let output = o.script(&o.validate_script(), &[&xlsx_link_s], &base)?;
    assert_ok(&output, "validate xlsx through symlinked root")?;
    if !String::from_utf8_lossy(&output.stdout)
        .contains("No XSD schema validation is performed for xlsx-family files")
    {
        return Err(format!("validate xlsx symlink message: {}", combined(&output)).into());
    }
    Ok(())
}

#[test]
fn clean_removes_unreferenced_files_on_a_valid_deck() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("clean_valid")?;
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");
    let deck = base.join("deck");
    write_deck(&deck, &presentation, true)?;
    write_file(&deck, "ppt/slides/slide2.xml", SLIDE)?;
    write_file(&deck, "ppt/slides/_rels/slide2.xml.rels", SLIDE_RELS)?;
    write_file(
        &deck,
        "ppt/charts/_rels/chart1.xml.rels",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"/>
"#,
    )?;
    write_file(&deck, "ppt/media/orphan.png", "PNG")?;
    write_file(&deck, "[trash]/junk.txt", "junk")?;
    let deck_s = path_str(&deck)?;
    let output = o.script(&o.pptx_script("clean.py"), &[&deck_s], &base)?;
    assert_ok(&output, "clean valid deck")?;
    for removed in [
        "ppt/slides/slide2.xml",
        "ppt/slides/_rels/slide2.xml.rels",
        "ppt/charts/_rels/chart1.xml.rels",
        "ppt/media/orphan.png",
        "[trash]",
    ] {
        if deck.join(removed).exists() {
            return Err(format!("clean kept {removed}").into());
        }
    }
    if !deck.join("ppt/slides/slide1.xml").exists() {
        return Err("clean removed the listed slide".into());
    }
    Ok(())
}

#[test]
fn comment_adds_comment_on_a_valid_docx() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("comment_valid")?;
    let doc = base.join("doc");
    write_docx(&doc)?;
    let doc_s = path_str(&doc)?;
    let output = o.script(&o.docx_script("comment.py"), &[&doc_s, "hello"], &base)?;
    assert_ok(&output, "comment valid docx")?;
    let comments = fs::read_to_string(doc.join("word/comments.xml"))?;
    if !comments.contains("hello") {
        return Err(format!("comment text missing: {comments}").into());
    }
    for file in ["commentsExtended.xml", "commentsIds.xml", "commentsExtensible.xml"] {
        if !doc.join("word").join(file).is_file() {
            return Err(format!("comment satellite {file} missing").into());
        }
    }
    Ok(())
}

#[test]
fn comment_refuses_escaping_relationship_without_mutating_the_package() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("m8_comment_escape")?;
    let doc = base.join("doc");
    write_docx(&doc)?;
    write_file(&doc, "word/_rels/document.xml.rels", DOC_RELS_ESCAPING_COMMENTS)?;
    let before = snapshot(&doc)?;
    let doc_s = path_str(&doc)?;
    let output = o.script(&o.docx_script("comment.py"), &[&doc_s, "injected"], &base)?;
    assert_refused(
        &output,
        "escaping comments relationship",
        1,
        &["relationship target escapes the package"],
    )?;
    if snapshot(&doc)? != before {
        return Err("refused comment mutated the package".into());
    }
    if doc.join("word/comments.xml").exists() {
        return Err("refused comment left word/comments.xml".into());
    }
    Ok(())
}

#[test]
fn comment_refuses_malformed_content_types_without_mutating_the_package() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("comment_malformed_ct")?;
    let doc = base.join("doc");
    write_docx(&doc)?;
    write_file(&doc, "[Content_Types].xml", TRUNCATED_DOC_CONTENT_TYPES)?;
    let before = snapshot(&doc)?;
    let doc_s = path_str(&doc)?;
    let output = o.script(&o.docx_script("comment.py"), &[&doc_s, "hello"], &base)?;
    assert_refused(&output, "malformed content types", 1, &[])?;
    if snapshot(&doc)? != before {
        return Err("refused comment mutated the package".into());
    }
    Ok(())
}

#[test]
fn comment_refuses_malformed_comments_extended_without_mutating_the_package() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("comment_malformed_ext")?;
    let doc = base.join("doc");
    write_docx(&doc)?;
    write_file(&doc, "word/commentsExtended.xml", MALFORMED_COMMENTS_EXTENDED)?;
    let before = snapshot(&doc)?;
    let doc_s = path_str(&doc)?;
    let output = o.script(&o.docx_script("comment.py"), &[&doc_s, "hello"], &base)?;
    assert_refused(&output, "malformed commentsExtended", 1, &[])?;
    if snapshot(&doc)? != before {
        return Err("refused comment mutated the package".into());
    }
    Ok(())
}

#[test]
fn comment_refuses_wrong_root_comment_parts_without_mutating_the_package() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("comment_wrong_root")?;
    let cases = [
        (
            "content_types",
            "[Content_Types].xml",
            "[Content_Types].xml has unexpected root element <foo> (expected <Types>)",
        ),
        (
            "document_rels",
            "word/_rels/document.xml.rels",
            "word/_rels/document.xml.rels has unexpected root element <foo> (expected <Relationships>)",
        ),
        (
            "comments",
            "word/comments.xml",
            "word/comments.xml has unexpected root element <foo> (expected <w:comments>)",
        ),
        (
            "commentsExtended",
            "word/commentsExtended.xml",
            "word/commentsExtended.xml has unexpected root element <foo> (expected <w15:commentsEx>)",
        ),
        (
            "commentsIds",
            "word/commentsIds.xml",
            "word/commentsIds.xml has unexpected root element <foo> (expected <w16cid:commentsIds>)",
        ),
        (
            "commentsExtensible",
            "word/commentsExtensible.xml",
            "word/commentsExtensible.xml has unexpected root element <foo> (expected <w16cex:commentsExtensible>)",
        ),
    ];
    for (name, part, needle) in cases {
        let doc = base.join(name);
        write_docx(&doc)?;
        write_file(&doc, part, WRONG_ROOT_XML)?;
        let before = snapshot(&doc)?;
        let doc_s = path_str(&doc)?;
        let output = o.script(&o.docx_script("comment.py"), &[&doc_s, "hello"], &base)?;
        assert_refused(&output, &format!("wrong-root {part}"), 1, &[needle])?;
        if snapshot(&doc)? != before {
            return Err(format!("refused comment on wrong-root {part} mutated the package").into());
        }
    }
    Ok(())
}

#[test]
fn comment_refuses_illegal_control_characters_without_mutating_the_package() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("comment_illegal_control")?;
    let doc = base.join("doc");
    write_docx(&doc)?;
    let before = snapshot(&doc)?;
    let doc_s = path_str(&doc)?;
    let output = o.script(&o.docx_script("comment.py"), &[&doc_s, "bad\u{000b}text"], &base)?;
    assert_refused(&output, "illegal control character", 1, &[])?;
    if snapshot(&doc)? != before {
        return Err("refused comment with control character mutated the package".into());
    }
    if !String::from_utf8_lossy(&output.stderr).contains("comments.xml") {
        return Err(format!("refusal did not name the fragment: {}", combined(&output)).into());
    }
    Ok(())
}

#[test]
fn comment_refuses_malformed_raw_xml_without_mutating_the_package() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("comment_malformed_raw")?;
    let doc = base.join("doc");
    write_docx(&doc)?;
    let before = snapshot(&doc)?;
    let doc_s = path_str(&doc)?;
    let output = o.script(&o.docx_script("comment.py"), &[&doc_s, "<w:p>", "--raw"], &base)?;
    assert_refused(&output, "malformed raw XML", 1, &[])?;
    if snapshot(&doc)? != before {
        return Err("refused comment with malformed raw XML mutated the package".into());
    }
    if !String::from_utf8_lossy(&output.stderr).contains("comments.xml") {
        return Err(format!("refusal did not name the fragment: {}", combined(&output)).into());
    }
    Ok(())
}

#[test]
fn comment_refuses_malformed_parent_para_id_and_nests_a_valid_reply() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("m9_comment_para_id")?;
    let doc = base.join("doc");
    write_docx(&doc)?;
    write_file(&doc, "word/comments.xml", CRAFTED_PARENT_COMMENTS)?;
    let before = snapshot(&doc)?;
    let doc_s = path_str(&doc)?;
    let output =
        o.script(&o.docx_script("comment.py"), &[&doc_s, "a reply", "--parent", "0"], &base)?;
    assert_refused(&output, "malformed parent paraId", 1, &["malformed w14:paraId"])?;
    if snapshot(&doc)? != before {
        return Err("refused reply mutated the package".into());
    }
    if doc.join("word/commentsExtended.xml").exists() {
        return Err("refused reply wrote word/commentsExtended.xml".into());
    }

    let good = base.join("good");
    write_docx(&good)?;
    write_file(&good, "word/comments.xml", VALID_PARENT_COMMENTS)?;
    let good_s = path_str(&good)?;
    let output =
        o.script(&o.docx_script("comment.py"), &[&good_s, "a reply", "--parent", "0"], &base)?;
    assert_ok(&output, "valid parent reply")?;
    let ext = fs::read_to_string(good.join("word/commentsExtended.xml"))?;
    if !ext.contains("w15:paraIdParent=\"1A2B3C4D\"") {
        return Err(format!("valid parent reply did not nest: {ext}").into());
    }
    if ext.matches("<w15:commentEx").count() != 1 {
        return Err(format!("valid parent reply wrote wrong commentEx count: {ext}").into());
    }
    let comments = fs::read_to_string(good.join("word/comments.xml"))?;
    if comments.matches("<w:comment ").count() != 2 || !comments.contains("a reply") {
        return Err(format!("valid parent reply was not added to comments.xml: {comments}").into());
    }
    Ok(())
}

#[test]
fn merge_runs_merges_adjacent_runs_on_a_valid_docx() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("merge_runs_valid")?;
    let doc = base.join("doc");
    write_docx(&doc)?;
    let doc_s = path_str(&doc)?;
    let output = o.script(&o.docx_script("merge_runs.py"), &[&doc_s], &base)?;
    assert_ok(&output, "merge_runs valid docx")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !stdout.contains("Merged 1 runs") {
        return Err(format!("merge_runs summary: {stdout}").into());
    }
    let text = fs::read_to_string(doc.join("word/document.xml"))?;
    if text.contains("proofErr") || text.matches("<w:r>").count() != 1 {
        return Err(format!("merge_runs output unexpected: {text}").into());
    }
    if !text.contains("Hello world") {
        return Err(format!("merge_runs text: {text}").into());
    }
    Ok(())
}

#[test]
fn office_scripts_run_without_lxml() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("without_lxml")?;
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");

    let deck = base.join("deck");
    write_deck(&deck, &presentation, true)?;
    let deck_s = path_str(&deck)?;
    assert_ok(
        &o.script(&o.pptx_script("add_slide.py"), &[&deck_s, "slideLayout1.xml"], &base)?,
        "add_slide layout",
    )?;
    let dup_deck = base.join("dup");
    write_deck(&dup_deck, &presentation, true)?;
    let dup_s = path_str(&dup_deck)?;
    assert_ok(
        &o.script(&o.pptx_script("add_slide.py"), &[&dup_s, "slide1.xml"], &base)?,
        "add_slide duplicate",
    )?;
    assert_ok(&o.script(&o.pptx_script("clean.py"), &[&deck_s], &base)?, "clean")?;

    let doc = base.join("doc");
    write_docx(&doc)?;
    let doc_s = path_str(&doc)?;
    assert_ok(&o.script(&o.docx_script("comment.py"), &[&doc_s, "hello"], &base)?, "comment")?;
    assert_ok(&o.script(&o.docx_script("merge_runs.py"), &[&doc_s], &base)?, "merge_runs")?;

    let check = base.join("doc.docx");
    write_docx(&check)?;
    let outside = base.join("outside");
    fs::create_dir_all(&outside)?;
    write_file(&outside, "document.xml", PADDED_DOCUMENT)?;
    let link = check.join("word/document.xml");
    fs::remove_file(&link)?;
    symlink(outside.join("document.xml"), &link)?;
    let check_s = path_str(&check)?;
    let output = o.script(&o.validate_script(), &[&check_s, "--auto-repair"], &base)?;
    if output.status.code() != Some(2) {
        return Err(format!("validate without lxml: {}", combined(&output)).into());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_stderr_line(&stderr, "Error: package contains a symlink: word/document.xml")?;
    assert_stderr_clean_error(&output, "validate without lxml")?;
    Ok(())
}

#[test]
fn package_unreadable_directory_is_refused() -> TestResult<()> {
    let o = Office::new()?;
    let base = o.work("unreadable_directory")?;
    let probe = o.code("import os\nprint(os.geteuid())", &[], &base)?;
    assert_ok(&probe, "geteuid probe")?;
    if String::from_utf8_lossy(&probe.stdout).trim() == "0" {
        // root bypasses mode-000 directory read checks.
        return Ok(());
    }
    let presentation =
        presentation_default("<sldIdLst><sldId id=\"256\" r:id=\"rId2\"/></sldIdLst>");

    let deck = base.join("clean-deck");
    write_deck(&deck, &presentation, true)?;
    fs::create_dir_all(deck.join("ppt/theme"))?;
    let before_deck = snapshot(&deck)?;
    set_mode(&deck.join("ppt/theme"), 0o000)?;
    let deck_s = path_str(&deck)?;
    let output = o.script(&o.pptx_script("clean.py"), &[&deck_s], &base)?;
    set_mode(&deck.join("ppt/theme"), 0o755)?;
    assert_refused(
        &output,
        "clean unreadable directory",
        1,
        &["cannot read package directory: ppt/theme", "Nothing was deleted."],
    )?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_stderr_line_starting_with(&stderr, "Error: cannot read package directory: ppt/theme (")?;
    assert_stderr_line(&stderr, "Nothing was deleted.")?;
    if snapshot(&deck)? != before_deck {
        return Err("clean unreadable directory mutated the package".into());
    }

    let doc = base.join("comment-doc");
    write_docx(&doc)?;
    fs::create_dir_all(doc.join("word/locked"))?;
    let before_doc = snapshot(&doc)?;
    set_mode(&doc.join("word/locked"), 0o000)?;
    let doc_s = path_str(&doc)?;
    let output = o.script(&o.docx_script("comment.py"), &[&doc_s, "injected"], &base)?;
    set_mode(&doc.join("word/locked"), 0o755)?;
    assert_refused(
        &output,
        "comment unreadable directory",
        1,
        &["cannot read package directory: word/locked"],
    )?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_stderr_line_starting_with(
        &stderr,
        "Error: cannot read package directory: word/locked (",
    )?;
    if snapshot(&doc)? != before_doc {
        return Err("comment unreadable directory mutated the document".into());
    }

    let unpacked = base.join("deck.pptx");
    write_deck(&unpacked, &presentation, true)?;
    fs::create_dir_all(unpacked.join("ppt/theme"))?;
    let before_unpacked = snapshot(&unpacked)?;
    set_mode(&unpacked.join("ppt/theme"), 0o000)?;
    let unpacked_s = path_str(&unpacked)?;
    let output = o.script(&o.validate_script(), &[&unpacked_s], &base)?;
    set_mode(&unpacked.join("ppt/theme"), 0o755)?;
    if output.status.code() != Some(2) {
        return Err(
            format!("validate unreadable directory must exit 2: {}", combined(&output)).into()
        );
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_stderr_line_starting_with(&stderr, "Error: cannot read package directory: ppt/theme (")?;
    assert_stderr_clean_error(&output, "validate unreadable directory")?;
    if snapshot(&unpacked)? != before_unpacked {
        return Err("validate unreadable directory mutated the package".into());
    }
    Ok(())
}
