//! Typed read-modify-write parsers and writers for the five small, well-known OOXML parts
//! (`docProps/core.xml`, `docProps/app.xml`, `docProps/custom.xml`, `*.rels`, `[Content_Types].xml`)
//! preserving unknown child elements verbatim and matching strictly by namespace URI + local name
//! (ADR-011, T2 #1, O1, O8).

use std::collections::HashSet;
use std::io::{Cursor, Write};

use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};
use quick_xml::name::ResolveResult;
use quick_xml::{NsReader, Writer, XmlVersion};
use serde::{Deserialize, Serialize};

use super::parts::percent_decode_path;
use super::w3cdtf::OoxmlDate;
use super::xml_guard::validate_and_decode_xml;
use crate::error::AppError;

// ---------- Namespace URIs ----------

pub const NS_CP: &str = "http://schemas.openxmlformats.org/package/2006/metadata/core-properties";
pub const NS_DC: &str = "http://purl.org/dc/elements/1.1/";
pub const NS_DCTERMS: &str = "http://purl.org/dc/terms/";
pub const NS_DCMITYPE: &str = "http://purl.org/dc/dcmitype/";
pub const NS_XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

pub const NS_EP_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/extended-properties";
pub const NS_EP_STRICT: &str = "http://purl.oclc.org/ooxml/officeDocument/extendedProperties";
pub const NS_VT_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes";
pub const NS_VT_STRICT: &str = "http://purl.oclc.org/ooxml/officeDocument/docPropsVTypes";

pub const NS_CUSTOM_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/custom-properties";
pub const NS_CUSTOM_STRICT: &str = "http://purl.oclc.org/ooxml/officeDocument/customProperties";

pub const NS_RELS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
pub const NS_CONTENT_TYPES: &str = "http://schemas.openxmlformats.org/package/2006/content-types";

// =================================================================================================
// 1. docProps/core.xml
// =================================================================================================

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreProperties {
    pub title: Option<String>,
    pub subject: Option<String>,
    pub creator: Option<String>,
    pub keywords: Option<String>,
    pub description: Option<String>,
    pub last_modified_by: Option<String>,
    pub revision: Option<u32>,
    pub created: Option<OoxmlDate>,
    pub modified: Option<OoxmlDate>,
    pub last_printed: Option<OoxmlDate>,
    pub category: Option<String>,
    pub content_status: Option<String>,
    pub identifier: Option<String>,
    pub language: Option<String>,
    pub version: Option<String>,
    /// Unknown child elements preserved verbatim so round-trips never silently drop vendor properties.
    #[serde(skip)]
    pub unknown_children: Vec<Vec<u8>>,
    /// Namespace declarations (`xmlns`, `xmlns:*`) on the original root, re-emitted on rewrite so the
    /// prefixes used by preserved children stay declared.
    #[serde(skip)]
    pub root_namespace_decls: Vec<(String, String)>,
    /// Attributes found on recognised fields (for example `xml:lang` on `dc:title`), keyed by field
    /// and re-emitted whenever that field is written. `xsi:type` is not kept: dates get their own.
    #[serde(skip)]
    pub field_attributes: Vec<(String, Vec<(String, String)>)>,
}

/// Message used when a property part cannot be rewritten without changing what its preserved
/// content means (a prefix the canonical writer needs is bound to a different namespace).
const UNREWRITABLE_PROPERTIES: &str =
    "This document's properties are stored in an unusual way that MetaForge cannot rewrite safely.";

/// Compares two optional dates by the text stored in the file.
fn same_date_text(a: &Option<OoxmlDate>, b: &Option<OoxmlDate>) -> bool {
    a.as_ref().map(|d| d.raw.trim()) == b.as_ref().map(|d| d.raw.trim())
}

impl CoreProperties {
    /// True when every recognised field (everything except preserved raw XML) matches `other`.
    /// Dates are compared by the text written to the file.
    pub fn same_fields(&self, other: &Self) -> bool {
        self.title == other.title
            && self.subject == other.subject
            && self.creator == other.creator
            && self.keywords == other.keywords
            && self.description == other.description
            && self.last_modified_by == other.last_modified_by
            && self.revision == other.revision
            && same_date_text(&self.created, &other.created)
            && same_date_text(&self.modified, &other.modified)
            && same_date_text(&self.last_printed, &other.last_printed)
            && self.category == other.category
            && self.content_status == other.content_status
            && self.identifier == other.identifier
            && self.language == other.language
            && self.version == other.version
    }

    fn attrs_for(&self, field: &str) -> &[(String, String)] {
        self.field_attributes
            .iter()
            .find(|(k, _)| k == field)
            .map(|(_, v)| v.as_slice())
            .unwrap_or(&[])
    }

    /// Parses `docProps/core.xml`. Rejects duplicate standard properties, non-numeric `cp:revision`,
    /// malformed `dcterms:created`/`modified` dates, DOCTYPEs, and disallowed encodings (T2, Appendix A.6).
    pub fn parse(raw: &[u8]) -> Result<Self, AppError> {
        let xml = validate_and_decode_xml(raw)?;
        let mut reader = NsReader::from_reader(xml.as_ref());
        let mut buf = Vec::new();
        let mut props = Self::default();
        let mut seen_fields: HashSet<&'static str> = HashSet::new();
        let mut in_root = false;

        loop {
            buf.clear();
            let (ns, event) = reader
                .read_resolved_event_into(&mut buf)
                .map_err(|_| AppError::MalformedPackage)?;
            match event {
                Event::Start(ref e) if !in_root => {
                    if !matches_ns(&ns, NS_CP) || e.local_name().as_ref() != "coreProperties" {
                        return Err(AppError::MalformedPackage);
                    }
                    props.root_namespace_decls = namespace_decls(e)?;
                    in_root = true;
                }
                Event::Empty(ref e) if !in_root => {
                    if !matches_ns(&ns, NS_CP) || e.local_name().as_ref() != "coreProperties" {
                        return Err(AppError::MalformedPackage);
                    }
                    return Ok(props);
                }
                Event::Start(ref e) if in_root => {
                    let local = e.local_name().as_ref().to_owned();
                    let ns_str = ns_to_str(&ns).map(str::to_owned);
                    if let Some(field_key) = classify_core_field(ns_str.as_deref(), &local) {
                        if !seen_fields.insert(field_key) {
                            // Word refuses duplicate core properties (office-lab.ps1 W13).
                            return Err(AppError::MalformedPackage);
                        }
                        if matches!(field_key, "created" | "modified")
                            && !has_w3cdtf_xsi_type(&reader, e)?
                        {
                            // Word & Excel refuse core dates missing xsi:type="dcterms:W3CDTF" (W8/X6).
                            return Err(AppError::MalformedPackage);
                        }
                        let attrs = field_attrs_without_xsi_type(&reader, e)?;
                        if !attrs.is_empty() {
                            props.field_attributes.push((field_key.to_owned(), attrs));
                        }
                        let text = read_simple_element_text(&mut reader)?;
                        assign_core_field(&mut props, field_key, text)?;
                    } else {
                        let raw_child = capture_element_raw(&mut reader, e)?;
                        props.unknown_children.push(raw_child);
                    }
                }
                Event::Empty(ref e) if in_root => {
                    let local = e.local_name().as_ref().to_owned();
                    let ns_str = ns_to_str(&ns).map(str::to_owned);
                    if let Some(field_key) = classify_core_field(ns_str.as_deref(), &local) {
                        if !seen_fields.insert(field_key) {
                            return Err(AppError::MalformedPackage);
                        }
                        assign_core_field(&mut props, field_key, String::new())?;
                    } else {
                        props.unknown_children.push(serialize_empty_event(e)?);
                    }
                }
                Event::End(_) if in_root => break,
                Event::Eof => break,
                _ => {}
            }
        }
        if !in_root {
            return Err(AppError::MalformedPackage);
        }
        Ok(props)
    }

    /// Serializes canonical `docProps/core.xml` enforcing `xsi:type="dcterms:W3CDTF"` on `created` and
    /// `modified`, single occurrence per field, and preserving unknown child elements verbatim.
    pub fn to_xml_bytes(&self) -> Result<Vec<u8>, AppError> {
        let mut writer = Writer::new(Cursor::new(Vec::new()));
        writer
            .write_event(Event::Decl(BytesDecl::new(
                "1.0",
                Some("UTF-8"),
                Some("yes"),
            )))
            .map_err(|_| AppError::Internal)?;

        const CANONICAL: [(&str, &str); 5] = [
            ("xmlns:cp", NS_CP),
            ("xmlns:dc", NS_DC),
            ("xmlns:dcterms", NS_DCTERMS),
            ("xmlns:dcmitype", NS_DCMITYPE),
            ("xmlns:xsi", NS_XSI),
        ];
        let root =
            root_with_namespaces("cp:coreProperties", &CANONICAL, &self.root_namespace_decls)?;
        writer
            .write_event(Event::Start(root))
            .map_err(|_| AppError::Internal)?;

        let w = &mut writer;
        write_field(
            w,
            "dc:title",
            self.title.as_deref(),
            self.attrs_for("title"),
        )?;
        write_field(
            w,
            "dc:subject",
            self.subject.as_deref(),
            self.attrs_for("subject"),
        )?;
        write_field(
            w,
            "dc:creator",
            self.creator.as_deref(),
            self.attrs_for("creator"),
        )?;
        write_field(
            w,
            "cp:keywords",
            self.keywords.as_deref(),
            self.attrs_for("keywords"),
        )?;
        write_field(
            w,
            "dc:description",
            self.description.as_deref(),
            self.attrs_for("description"),
        )?;
        write_field(
            w,
            "cp:lastModifiedBy",
            self.last_modified_by.as_deref(),
            self.attrs_for("last_modified_by"),
        )?;
        if let Some(rev) = self.revision {
            let s = rev.to_string();
            write_field(w, "cp:revision", Some(&s), self.attrs_for("revision"))?;
        }
        if let Some(printed) = &self.last_printed {
            write_field(
                w,
                "cp:lastPrinted",
                Some(&printed.raw),
                self.attrs_for("last_printed"),
            )?;
        }
        if let Some(created) = &self.created {
            write_w3cdtf_elem(
                w,
                "dcterms:created",
                &created.raw,
                self.attrs_for("created"),
            )?;
        }
        if let Some(modified) = &self.modified {
            write_w3cdtf_elem(
                w,
                "dcterms:modified",
                &modified.raw,
                self.attrs_for("modified"),
            )?;
        }
        write_field(
            w,
            "cp:category",
            self.category.as_deref(),
            self.attrs_for("category"),
        )?;
        write_field(
            w,
            "cp:contentStatus",
            self.content_status.as_deref(),
            self.attrs_for("content_status"),
        )?;
        write_field(
            w,
            "dc:identifier",
            self.identifier.as_deref(),
            self.attrs_for("identifier"),
        )?;
        write_field(
            w,
            "dc:language",
            self.language.as_deref(),
            self.attrs_for("language"),
        )?;
        write_field(
            w,
            "cp:version",
            self.version.as_deref(),
            self.attrs_for("version"),
        )?;

        for unknown in &self.unknown_children {
            writer
                .get_mut()
                .write_all(unknown)
                .map_err(|_| AppError::Internal)?;
        }

        writer
            .write_event(Event::End(BytesEnd::new("cp:coreProperties")))
            .map_err(|_| AppError::Internal)?;
        Ok(writer.into_inner().into_inner())
    }
}

fn classify_core_field(ns: Option<&str>, local: &str) -> Option<&'static str> {
    match (ns, local) {
        (Some(NS_DC), "title") => Some("title"),
        (Some(NS_DC), "subject") => Some("subject"),
        (Some(NS_DC), "creator") => Some("creator"),
        (Some(NS_DC), "description") => Some("description"),
        (Some(NS_DC), "identifier") => Some("identifier"),
        (Some(NS_DC), "language") => Some("language"),
        (Some(NS_CP), "keywords") => Some("keywords"),
        (Some(NS_CP), "lastModifiedBy") => Some("last_modified_by"),
        (Some(NS_CP), "revision") => Some("revision"),
        (Some(NS_CP), "lastPrinted") => Some("last_printed"),
        (Some(NS_CP), "category") => Some("category"),
        (Some(NS_CP), "contentStatus") => Some("content_status"),
        (Some(NS_CP), "version") => Some("version"),
        (Some(NS_DCTERMS), "created") => Some("created"),
        (Some(NS_DCTERMS), "modified") => Some("modified"),
        _ => None,
    }
}

fn has_w3cdtf_xsi_type(reader: &NsReader<&[u8]>, e: &BytesStart<'_>) -> Result<bool, AppError> {
    for attr in e.attributes() {
        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
        let (attr_ns, attr_local) = reader.resolver().resolve_attribute(attr.key);
        if matches_ns(&attr_ns, NS_XSI) && attr_local.as_ref() == "type" {
            let val = attr
                .normalized_value(XmlVersion::Explicit1_0)
                .map_err(|_| AppError::MalformedPackage)?;
            if val == "dcterms:W3CDTF" || val.ends_with(":W3CDTF") || val == "W3CDTF" {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn assign_core_field(
    props: &mut CoreProperties,
    key: &'static str,
    text: String,
) -> Result<(), AppError> {
    let opt = (!text.is_empty()).then_some(text);
    match key {
        "title" => props.title = opt,
        "subject" => props.subject = opt,
        "creator" => props.creator = opt,
        "keywords" => props.keywords = opt,
        "description" => props.description = opt,
        "last_modified_by" => props.last_modified_by = opt,
        "category" => props.category = opt,
        "content_status" => props.content_status = opt,
        "identifier" => props.identifier = opt,
        "language" => props.language = opt,
        "version" => props.version = opt,
        "revision" => {
            if let Some(s) = opt {
                let rev = s.trim().parse::<u32>().map_err(|_| {
                    AppError::InvalidProperty(
                        "This document's revision number is not a whole number, so MetaForge cannot read its properties."
                            .to_owned(),
                    )
                })?;
                props.revision = Some(rev);
            }
        }
        "created" => {
            if let Some(s) = opt {
                props.created = Some(parse_document_date(&s, "creation")?);
            }
        }
        "modified" => {
            if let Some(s) = opt {
                props.modified = Some(parse_document_date(&s, "last-saved")?);
            }
        }
        "last_printed" => {
            if let Some(s) = opt {
                props.last_printed = Some(parse_document_date(&s, "last-printed")?);
            }
        }
        _ => {}
    }
    Ok(())
}

/// Dates stored inside the document get their own message: nothing was requested by the user and
/// the file system is not involved, so the generic invalid-timestamp text would be untrue here.
fn parse_document_date(text: &str, which: &str) -> Result<OoxmlDate, AppError> {
    OoxmlDate::parse(text).map_err(|_| {
        AppError::InvalidProperty(format!(
            "This document's {which} date is not in a format MetaForge can read."
        ))
    })
}

// =================================================================================================
// 2. docProps/app.xml
// =================================================================================================

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppProperties {
    pub company: Option<String>,
    pub manager: Option<String>,
    pub total_time: Option<u32>,
    pub application: Option<String>,
    pub app_version: Option<String>,
    pub template: Option<String>,
    pub hyperlink_base: Option<String>,
    #[serde(skip)]
    pub is_strict_ns: bool,
    /// Preserves all other child elements (Pages, Words, HeadingPairs, TitlesOfParts, DocSecurity, etc.) verbatim.
    #[serde(skip)]
    pub preserved_children: Vec<Vec<u8>>,
    /// Namespace declarations on the original root, re-emitted so preserved children keep their
    /// prefixes bound (a file written with `ns0:`/`ns1:` prefixes stays readable).
    #[serde(skip)]
    pub root_namespace_decls: Vec<(String, String)>,
}

impl AppProperties {
    /// True when every editable field matches `other` (preserved raw XML is not compared).
    pub fn same_fields(&self, other: &Self) -> bool {
        self.company == other.company
            && self.manager == other.manager
            && self.total_time == other.total_time
            && self.application == other.application
            && self.app_version == other.app_version
            && self.template == other.template
            && self.hyperlink_base == other.hyperlink_base
    }

    pub fn parse(raw: &[u8]) -> Result<Self, AppError> {
        let xml = validate_and_decode_xml(raw)?;
        let mut reader = NsReader::from_reader(xml.as_ref());
        let mut buf = Vec::new();
        let mut props = Self::default();
        let mut in_root = false;

        loop {
            buf.clear();
            let (ns, event) = reader
                .read_resolved_event_into(&mut buf)
                .map_err(|_| AppError::MalformedPackage)?;
            match event {
                Event::Start(ref e) if !in_root => {
                    let is_ep =
                        matches_ns(&ns, NS_EP_TRANSITIONAL) || matches_ns(&ns, NS_EP_STRICT);
                    if !is_ep || e.local_name().as_ref() != "Properties" {
                        return Err(AppError::MalformedPackage);
                    }
                    props.is_strict_ns = matches_ns(&ns, NS_EP_STRICT);
                    props.root_namespace_decls = namespace_decls(e)?;
                    in_root = true;
                }
                Event::Empty(ref e) if !in_root => {
                    let is_ep =
                        matches_ns(&ns, NS_EP_TRANSITIONAL) || matches_ns(&ns, NS_EP_STRICT);
                    if !is_ep || e.local_name().as_ref() != "Properties" {
                        return Err(AppError::MalformedPackage);
                    }
                    props.is_strict_ns = matches_ns(&ns, NS_EP_STRICT);
                    return Ok(props);
                }
                Event::Start(ref e) if in_root => {
                    let is_ep =
                        matches_ns(&ns, NS_EP_TRANSITIONAL) || matches_ns(&ns, NS_EP_STRICT);
                    let local = e.local_name().as_ref().to_owned();
                    if is_ep && is_editable_app_field(&local) {
                        let text = read_simple_element_text(&mut reader)?;
                        assign_app_field(&mut props, &local, text)?;
                    } else {
                        let raw_child = capture_element_raw(&mut reader, e)?;
                        props.preserved_children.push(raw_child);
                    }
                }
                Event::Empty(ref e) if in_root => {
                    let is_ep =
                        matches_ns(&ns, NS_EP_TRANSITIONAL) || matches_ns(&ns, NS_EP_STRICT);
                    let local = e.local_name().as_ref().to_owned();
                    if is_ep && is_editable_app_field(&local) {
                        assign_app_field(&mut props, &local, String::new())?;
                    } else {
                        props.preserved_children.push(serialize_empty_event(e)?);
                    }
                }
                Event::End(_) if in_root => break,
                Event::Eof => break,
                _ => {}
            }
        }
        if !in_root {
            return Err(AppError::MalformedPackage);
        }
        Ok(props)
    }

    pub fn to_xml_bytes(&self) -> Result<Vec<u8>, AppError> {
        let mut writer = Writer::new(Cursor::new(Vec::new()));
        writer
            .write_event(Event::Decl(BytesDecl::new(
                "1.0",
                Some("UTF-8"),
                Some("yes"),
            )))
            .map_err(|_| AppError::Internal)?;

        let ep_ns = if self.is_strict_ns {
            NS_EP_STRICT
        } else {
            NS_EP_TRANSITIONAL
        };
        let vt_ns = if self.is_strict_ns {
            NS_VT_STRICT
        } else {
            NS_VT_TRANSITIONAL
        };

        let canonical = [("xmlns", ep_ns), ("xmlns:vt", vt_ns)];
        let root = root_with_namespaces("Properties", &canonical, &self.root_namespace_decls)?;
        writer
            .write_event(Event::Start(root))
            .map_err(|_| AppError::Internal)?;

        let w = &mut writer;
        write_field(w, "Template", self.template.as_deref(), &[])?;
        if let Some(tt) = self.total_time {
            let s = tt.to_string();
            write_field(w, "TotalTime", Some(&s), &[])?;
        }
        write_field(w, "Application", self.application.as_deref(), &[])?;
        write_field(w, "Manager", self.manager.as_deref(), &[])?;
        write_field(w, "Company", self.company.as_deref(), &[])?;
        write_field(w, "HyperlinkBase", self.hyperlink_base.as_deref(), &[])?;
        write_field(w, "AppVersion", self.app_version.as_deref(), &[])?;

        for preserved in &self.preserved_children {
            writer
                .get_mut()
                .write_all(preserved)
                .map_err(|_| AppError::Internal)?;
        }

        writer
            .write_event(Event::End(BytesEnd::new("Properties")))
            .map_err(|_| AppError::Internal)?;
        Ok(writer.into_inner().into_inner())
    }
}

fn is_editable_app_field(local: &str) -> bool {
    matches!(
        local,
        "Company"
            | "Manager"
            | "TotalTime"
            | "Application"
            | "AppVersion"
            | "Template"
            | "HyperlinkBase"
    )
}

fn assign_app_field(props: &mut AppProperties, local: &str, text: String) -> Result<(), AppError> {
    let opt = (!text.is_empty()).then_some(text);
    match local {
        "Company" => props.company = opt,
        "Manager" => props.manager = opt,
        "Application" => props.application = opt,
        "AppVersion" => props.app_version = opt,
        "Template" => props.template = opt,
        "HyperlinkBase" => props.hyperlink_base = opt,
        "TotalTime" => {
            if let Some(s) = opt {
                let mins = s.trim().parse::<u32>().map_err(|_| {
                    AppError::InvalidProperty(
                        "This document's total editing time is not a whole number of minutes, so MetaForge cannot read its properties."
                            .to_owned(),
                    )
                })?;
                props.total_time = Some(mins);
            }
        }
        _ => {}
    }
    Ok(())
}

// =================================================================================================
// 3. docProps/custom.xml (read-only inspection + sensitivity-label detection)
// =================================================================================================

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomProperty {
    pub name: String,
    pub value: String,
    /// True for Microsoft Purview / MIP sensitivity-label properties (`MSIP_Label_*`), which must
    /// never be auto-removed (O5).
    pub is_sensitivity_label: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomProperties {
    pub properties: Vec<CustomProperty>,
}

impl CustomProperties {
    pub fn parse(raw: &[u8]) -> Result<Self, AppError> {
        let xml = validate_and_decode_xml(raw)?;
        let mut reader = NsReader::from_reader(xml.as_ref());
        let mut buf = Vec::new();
        let mut out = Self::default();
        let mut in_root = false;

        loop {
            buf.clear();
            let (ns, event) = reader
                .read_resolved_event_into(&mut buf)
                .map_err(|_| AppError::MalformedPackage)?;
            match event {
                Event::Start(ref e) if !in_root => {
                    let ok = matches_ns(&ns, NS_CUSTOM_TRANSITIONAL)
                        || matches_ns(&ns, NS_CUSTOM_STRICT);
                    if !ok || e.local_name().as_ref() != "Properties" {
                        return Err(AppError::MalformedPackage);
                    }
                    in_root = true;
                }
                Event::Empty(ref e) if !in_root => {
                    let ok = matches_ns(&ns, NS_CUSTOM_TRANSITIONAL)
                        || matches_ns(&ns, NS_CUSTOM_STRICT);
                    if !ok || e.local_name().as_ref() != "Properties" {
                        return Err(AppError::MalformedPackage);
                    }
                    return Ok(out);
                }
                Event::Start(ref e) if in_root && e.local_name().as_ref() == "property" => {
                    let name = get_attr_value(e, "name")?.unwrap_or_default();
                    let value = read_nested_text(&mut reader)?;
                    let is_sensitivity_label = name.to_ascii_lowercase().starts_with("msip_label_");
                    out.properties.push(CustomProperty {
                        name,
                        value,
                        is_sensitivity_label,
                    });
                }
                Event::Empty(ref e) if in_root && e.local_name().as_ref() == "property" => {
                    let name = get_attr_value(e, "name")?.unwrap_or_default();
                    let is_sensitivity_label = name.to_ascii_lowercase().starts_with("msip_label_");
                    out.properties.push(CustomProperty {
                        name,
                        value: String::new(),
                        is_sensitivity_label,
                    });
                }
                Event::End(_) if in_root => break,
                Event::Eof => break,
                _ => {}
            }
        }
        Ok(out)
    }

    pub fn has_sensitivity_labels(&self) -> bool {
        self.properties.iter().any(|p| p.is_sensitivity_label)
    }
}

// =================================================================================================
// 4. *.rels
// =================================================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relationship {
    pub id: String,
    pub rel_type: String,
    pub target: String,
    pub target_mode: Option<String>,
    pub extra_attrs: Vec<(String, String)>,
}

impl Relationship {
    pub fn is_external(&self) -> bool {
        self.target_mode
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("External"))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Relationships {
    pub items: Vec<Relationship>,
}

impl Relationships {
    pub fn parse(raw: &[u8]) -> Result<Self, AppError> {
        let xml = validate_and_decode_xml(raw)?;
        let mut reader = NsReader::from_reader(xml.as_ref());
        let mut buf = Vec::new();
        let mut out = Self::default();
        let mut in_root = false;

        loop {
            buf.clear();
            let (ns, event) = reader
                .read_resolved_event_into(&mut buf)
                .map_err(|_| AppError::MalformedPackage)?;
            match event {
                Event::Start(ref e) if !in_root => {
                    if !matches_ns(&ns, NS_RELS) || e.local_name().as_ref() != "Relationships" {
                        return Err(AppError::MalformedPackage);
                    }
                    in_root = true;
                }
                Event::Empty(ref e) if !in_root => {
                    if !matches_ns(&ns, NS_RELS) || e.local_name().as_ref() != "Relationships" {
                        return Err(AppError::MalformedPackage);
                    }
                    return Ok(out);
                }
                Event::Empty(ref e) | Event::Start(ref e)
                    if in_root && e.local_name().as_ref() == "Relationship" =>
                {
                    let mut id = None;
                    let mut rel_type = None;
                    let mut target = None;
                    let mut target_mode = None;
                    let mut extra_attrs = Vec::new();
                    for attr in e.attributes() {
                        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
                        let k = attr.key.as_ref();
                        let v = attr
                            .normalized_value(XmlVersion::Explicit1_0)
                            .map_err(|_| AppError::MalformedPackage)?
                            .into_owned();
                        match k {
                            "Id" => id = Some(v),
                            "Type" => rel_type = Some(v),
                            "Target" => target = Some(v),
                            "TargetMode" => target_mode = Some(v),
                            other => extra_attrs.push((other.to_owned(), v)),
                        }
                    }
                    let (Some(id), Some(rel_type), Some(target)) = (id, rel_type, target) else {
                        return Err(AppError::MalformedPackage);
                    };
                    out.items.push(Relationship {
                        id,
                        rel_type,
                        target,
                        target_mode,
                        extra_attrs,
                    });
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if !in_root {
            return Err(AppError::MalformedPackage);
        }
        Ok(out)
    }

    pub fn to_xml_bytes(&self) -> Result<Vec<u8>, AppError> {
        let mut writer = Writer::new(Cursor::new(Vec::new()));
        writer
            .write_event(Event::Decl(BytesDecl::new(
                "1.0",
                Some("UTF-8"),
                Some("yes"),
            )))
            .map_err(|_| AppError::Internal)?;

        let mut root = BytesStart::new("Relationships");
        root.push_attribute((
            "xmlns",
            "http://schemas.openxmlformats.org/package/2006/relationships",
        ));
        writer
            .write_event(Event::Start(root))
            .map_err(|_| AppError::Internal)?;

        for rel in &self.items {
            let mut elem = BytesStart::new("Relationship");
            elem.push_attribute(("Id", rel.id.as_str()));
            elem.push_attribute(("Type", rel.rel_type.as_str()));
            elem.push_attribute(("Target", rel.target.as_str()));
            if let Some(mode) = &rel.target_mode {
                elem.push_attribute(("TargetMode", mode.as_str()));
            }
            for (k, v) in &rel.extra_attrs {
                elem.push_attribute((k.as_str(), v.as_str()));
            }
            writer
                .write_event(Event::Empty(elem))
                .map_err(|_| AppError::Internal)?;
        }

        writer
            .write_event(Event::End(BytesEnd::new("Relationships")))
            .map_err(|_| AppError::Internal)?;
        Ok(writer.into_inner().into_inner())
    }
}

// =================================================================================================
// 5. [Content_Types].xml
// =================================================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentTypeEntry {
    Default {
        extension: String,
        content_type: String,
    },
    Override {
        part_name: String,
        content_type: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContentTypes {
    pub entries: Vec<ContentTypeEntry>,
}

impl ContentTypes {
    pub fn parse(raw: &[u8]) -> Result<Self, AppError> {
        let xml = validate_and_decode_xml(raw)?;
        let mut reader = NsReader::from_reader(xml.as_ref());
        let mut buf = Vec::new();
        let mut out = Self::default();
        let mut in_root = false;

        loop {
            buf.clear();
            let (ns, event) = reader
                .read_resolved_event_into(&mut buf)
                .map_err(|_| AppError::MalformedPackage)?;
            match event {
                Event::Start(ref e) if !in_root => {
                    if !matches_ns(&ns, NS_CONTENT_TYPES) || e.local_name().as_ref() != "Types" {
                        return Err(AppError::MalformedPackage);
                    }
                    in_root = true;
                }
                Event::Empty(ref e) if !in_root => {
                    if !matches_ns(&ns, NS_CONTENT_TYPES) || e.local_name().as_ref() != "Types" {
                        return Err(AppError::MalformedPackage);
                    }
                    return Ok(out);
                }
                Event::Empty(ref e) | Event::Start(ref e) if in_root => {
                    match e.local_name().as_ref() {
                        "Default" => {
                            let extension = get_attr_value(e, "Extension")?
                                .ok_or(AppError::MalformedPackage)?;
                            let content_type = get_attr_value(e, "ContentType")?
                                .ok_or(AppError::MalformedPackage)?;
                            out.entries.push(ContentTypeEntry::Default {
                                extension,
                                content_type,
                            });
                        }
                        "Override" => {
                            let part_name =
                                get_attr_value(e, "PartName")?.ok_or(AppError::MalformedPackage)?;
                            let content_type = get_attr_value(e, "ContentType")?
                                .ok_or(AppError::MalformedPackage)?;
                            out.entries.push(ContentTypeEntry::Override {
                                part_name,
                                content_type,
                            });
                        }
                        _ => {}
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if !in_root {
            return Err(AppError::MalformedPackage);
        }
        Ok(out)
    }

    /// Resolves the OPC content type for the archive entry `part_path` (e.g. `"word/document.xml"`):
    /// an `<Override>` whose percent-decoded `PartName` names it, then one whose `PartName` as
    /// written names it (the order relationship targets are resolved in), both case-insensitive,
    /// then `<Default>` by extension.
    pub fn content_type_for(&self, part_path: &str) -> Option<&str> {
        let entry = part_path.trim_start_matches('/');
        for decode in [true, false] {
            for item in &self.entries {
                if let ContentTypeEntry::Override {
                    part_name,
                    content_type,
                } = item
                {
                    let written = part_name.trim_start_matches('/');
                    let name = if decode {
                        percent_decode_path(written)
                    } else {
                        written.to_owned()
                    };
                    if name.eq_ignore_ascii_case(entry) {
                        return Some(content_type.as_str());
                    }
                }
            }
        }
        let ext = part_path.rsplit_once('.')?.1;
        for entry in &self.entries {
            if let ContentTypeEntry::Default {
                extension,
                content_type,
            } = entry
                && extension.eq_ignore_ascii_case(ext)
            {
                return Some(content_type.as_str());
            }
        }
        None
    }

    /// Keeps only the `<Override>` entries whose `PartName` (as written) `keep` accepts. Returns
    /// true if any entry was removed.
    pub fn retain_overrides(&mut self, mut keep: impl FnMut(&str) -> bool) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| match entry {
            ContentTypeEntry::Default { .. } => true,
            ContentTypeEntry::Override { part_name, .. } => keep(part_name),
        });
        self.entries.len() != before
    }

    pub fn to_xml_bytes(&self) -> Result<Vec<u8>, AppError> {
        let mut writer = Writer::new(Cursor::new(Vec::new()));
        writer
            .write_event(Event::Decl(BytesDecl::new(
                "1.0",
                Some("UTF-8"),
                Some("yes"),
            )))
            .map_err(|_| AppError::Internal)?;

        let mut root = BytesStart::new("Types");
        root.push_attribute((
            "xmlns",
            "http://schemas.openxmlformats.org/package/2006/content-types",
        ));
        writer
            .write_event(Event::Start(root))
            .map_err(|_| AppError::Internal)?;

        for entry in &self.entries {
            match entry {
                ContentTypeEntry::Default {
                    extension,
                    content_type,
                } => {
                    let mut el = BytesStart::new("Default");
                    el.push_attribute(("Extension", extension.as_str()));
                    el.push_attribute(("ContentType", content_type.as_str()));
                    writer
                        .write_event(Event::Empty(el))
                        .map_err(|_| AppError::Internal)?;
                }
                ContentTypeEntry::Override {
                    part_name,
                    content_type,
                } => {
                    let mut el = BytesStart::new("Override");
                    el.push_attribute(("PartName", part_name.as_str()));
                    el.push_attribute(("ContentType", content_type.as_str()));
                    writer
                        .write_event(Event::Empty(el))
                        .map_err(|_| AppError::Internal)?;
                }
            }
        }

        writer
            .write_event(Event::End(BytesEnd::new("Types")))
            .map_err(|_| AppError::Internal)?;
        Ok(writer.into_inner().into_inner())
    }
}

// =================================================================================================
// Shared XML helpers
// =================================================================================================

fn matches_ns(res: &ResolveResult<'_>, expected: &str) -> bool {
    matches!(res, ResolveResult::Bound(ns) if ns.as_ref() == expected)
}

fn ns_to_str<'a>(res: &'a ResolveResult<'a>) -> Option<&'a str> {
    match res {
        ResolveResult::Bound(ns) => Some(ns.as_ref()),
        ResolveResult::Unbound | ResolveResult::Unknown(_) => None,
    }
}

fn get_attr_value(e: &BytesStart<'_>, target_key: &str) -> Result<Option<String>, AppError> {
    for attr in e.attributes() {
        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
        if attr.key.as_ref() == target_key {
            return Ok(Some(
                attr.normalized_value(XmlVersion::Explicit1_0)
                    .map_err(|_| AppError::MalformedPackage)?
                    .into_owned(),
            ));
        }
    }
    Ok(None)
}

fn read_simple_element_text(reader: &mut NsReader<&[u8]>) -> Result<String, AppError> {
    let mut buf = Vec::new();
    let mut text = String::new();
    let mut depth = 1usize;
    loop {
        buf.clear();
        let (_, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        match event {
            Event::Text(t) => {
                text.push_str(t.as_ref());
            }
            Event::GeneralRef(r) => {
                if let Some(ch) = r
                    .resolve_char_ref()
                    .map_err(|_| AppError::MalformedPackage)?
                {
                    text.push(ch);
                } else {
                    match r.as_ref() {
                        "amp" => text.push('&'),
                        "lt" => text.push('<'),
                        "gt" => text.push('>'),
                        "quot" => text.push('"'),
                        "apos" => text.push('\''),
                        _ => return Err(AppError::MalformedPackage),
                    }
                }
            }
            Event::CData(c) => {
                text.push_str(c.as_ref());
            }
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Event::Eof => return Err(AppError::MalformedPackage),
            _ => {}
        }
    }
    Ok(text)
}

fn read_nested_text(reader: &mut NsReader<&[u8]>) -> Result<String, AppError> {
    read_simple_element_text(reader)
}

fn capture_element_raw(
    reader: &mut NsReader<&[u8]>,
    start: &BytesStart<'_>,
) -> Result<Vec<u8>, AppError> {
    let mut writer = Writer::new(Cursor::new(Vec::new()));
    writer
        .write_event(Event::Start(start.to_owned()))
        .map_err(|_| AppError::Internal)?;
    let mut buf = Vec::new();
    let mut depth = 1usize;
    loop {
        buf.clear();
        let (_, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        match event {
            Event::Start(e) => {
                depth += 1;
                writer
                    .write_event(Event::Start(e))
                    .map_err(|_| AppError::Internal)?;
            }
            Event::End(e) => {
                depth -= 1;
                writer
                    .write_event(Event::End(e))
                    .map_err(|_| AppError::Internal)?;
                if depth == 0 {
                    break;
                }
            }
            Event::Eof => return Err(AppError::MalformedPackage),
            other => {
                writer.write_event(other).map_err(|_| AppError::Internal)?;
            }
        }
    }
    Ok(writer.into_inner().into_inner())
}

fn serialize_empty_event(empty: &BytesStart<'_>) -> Result<Vec<u8>, AppError> {
    let mut writer = Writer::new(Cursor::new(Vec::new()));
    writer
        .write_event(Event::Empty(empty.to_owned()))
        .map_err(|_| AppError::Internal)?;
    Ok(writer.into_inner().into_inner())
}

/// Raw `(key, value)` pairs of the `xmlns` / `xmlns:*` declarations on `e`. Values are kept as
/// written (still escaped), with any `"` re-escaped so they can be emitted inside double quotes.
fn namespace_decls(e: &BytesStart<'_>) -> Result<Vec<(String, String)>, AppError> {
    let mut out = Vec::new();
    for attr in e.attributes() {
        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
        let key = attr.key.as_ref();
        if key == "xmlns" || key.starts_with("xmlns:") {
            out.push((key.to_owned(), raw_value_for_double_quotes(&attr.value)));
        }
    }
    Ok(out)
}

/// Raw attributes of a recognised core field, except its `xsi:type` (dates are always written with
/// `xsi:type="dcterms:W3CDTF"`, so a second copy would duplicate the attribute).
fn field_attrs_without_xsi_type(
    reader: &NsReader<&[u8]>,
    e: &BytesStart<'_>,
) -> Result<Vec<(String, String)>, AppError> {
    let mut out = Vec::new();
    for attr in e.attributes() {
        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
        let (attr_ns, attr_local) = reader.resolver().resolve_attribute(attr.key);
        if matches_ns(&attr_ns, NS_XSI) && attr_local.as_ref() == "type" {
            continue;
        }
        out.push((
            attr.key.as_ref().to_owned(),
            raw_value_for_double_quotes(&attr.value),
        ));
    }
    Ok(out)
}

/// An attribute value as written in the source is already escaped, except that a single-quoted
/// value may contain a literal `"`. Escaping that quote keeps the value valid inside `"..."`.
fn raw_value_for_double_quotes(raw: &str) -> String {
    raw.replace('"', "&quot;")
}

/// Builds a root start tag with the canonical namespace declarations first, then every original
/// declaration that does not repeat one of them. If the original bound a canonical prefix to a
/// different namespace, preserved children using that prefix would change meaning, so the rewrite is
/// refused instead.
fn root_with_namespaces(
    tag: &str,
    canonical: &[(&str, &str)],
    original: &[(String, String)],
) -> Result<BytesStart<'static>, AppError> {
    let mut content = String::from(tag);
    for (k, v) in canonical {
        content.push_str(&format!(" {k}=\"{v}\""));
    }
    for (k, v) in original {
        if let Some((_, canon)) = canonical.iter().find(|(ck, _)| *ck == k.as_str()) {
            if v != canon {
                return Err(AppError::InvalidProperty(
                    UNREWRITABLE_PROPERTIES.to_owned(),
                ));
            }
            continue;
        }
        content.push_str(&format!(" {k}=\"{v}\""));
    }
    Ok(BytesStart::from_content(content, tag.len()))
}

fn start_with_attrs(tag: &str, attrs: &[(String, String)]) -> BytesStart<'static> {
    let mut content = String::from(tag);
    for (k, v) in attrs {
        content.push_str(&format!(" {k}=\"{v}\""));
    }
    BytesStart::from_content(content, tag.len())
}

fn write_field(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    tag: &str,
    value: Option<&str>,
    attrs: &[(String, String)],
) -> Result<(), AppError> {
    let Some(val) = value else {
        return Ok(());
    };
    writer
        .write_event(Event::Start(start_with_attrs(tag, attrs)))
        .map_err(|_| AppError::Internal)?;
    writer
        .write_event(Event::Text(BytesText::new(val)))
        .map_err(|_| AppError::Internal)?;
    writer
        .write_event(Event::End(BytesEnd::new(tag)))
        .map_err(|_| AppError::Internal)?;
    Ok(())
}

fn write_w3cdtf_elem(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    tag: &str,
    value: &str,
    attrs: &[(String, String)],
) -> Result<(), AppError> {
    let mut start = start_with_attrs(tag, attrs);
    start.push_attribute(("xsi:type", "dcterms:W3CDTF"));
    writer
        .write_event(Event::Start(start))
        .map_err(|_| AppError::Internal)?;
    writer
        .write_event(Event::Text(BytesText::new(value)))
        .map_err(|_| AppError::Internal)?;
    writer
        .write_event(Event::End(BytesEnd::new(tag)))
        .map_err(|_| AppError::Internal)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_CORE: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
  xmlns:dc="http://purl.org/dc/elements/1.1/"
  xmlns:dcterms="http://purl.org/dc/terms/"
  xmlns:dcmitype="http://purl.org/dc/dcmitype/"
  xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dc:title>Draft &amp; Notes</dc:title>
  <dc:creator>Alex Mercer</dc:creator>
  <cp:lastModifiedBy>Alex Mercer</cp:lastModifiedBy>
  <cp:revision>4</cp:revision>
  <dcterms:created xsi:type="dcterms:W3CDTF">2026-12-01T20:14:00Z</dcterms:created>
  <dcterms:modified xsi:type="dcterms:W3CDTF">2026-12-02T09:30:00Z</dcterms:modified>
</cp:coreProperties>"#;

    #[test]
    fn parses_and_round_trips_core_xml_with_nonstandard_prefixes() {
        let parsed = CoreProperties::parse(SAMPLE_CORE).unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Draft & Notes"));
        assert_eq!(parsed.creator.as_deref(), Some("Alex Mercer"));
        assert_eq!(parsed.revision, Some(4));

        let out = parsed.to_xml_bytes().unwrap();
        let reparsed = CoreProperties::parse(&out).unwrap();
        assert_eq!(parsed, reparsed);

        // Non-standard namespace prefixes must work identically (T2).
        let alt = br#"<?xml version="1.0" encoding="UTF-8"?>
<x:coreProperties xmlns:x="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
  xmlns:d="http://purl.org/dc/elements/1.1/"
  xmlns:dt="http://purl.org/dc/terms/"
  xmlns:s="http://www.w3.org/2001/XMLSchema-instance">
  <d:creator>Jordan Vance</d:creator>
  <dt:created s:type="dt:W3CDTF">2025-04-01</dt:created>
</x:coreProperties>"#;
        let p2 = CoreProperties::parse(alt).unwrap();
        assert_eq!(p2.creator.as_deref(), Some("Jordan Vance"));
        assert_eq!(p2.created.unwrap().raw, "2025-04-01");

        // Unknown child elements must survive round-trip verbatim.
        let with_unknown = br#"<?xml version="1.0" encoding="UTF-8"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
  xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>Keep</dc:title>
  <vendorTag xmlns="https://example.invalid/vendor">opaque-value</vendorTag>
</cp:coreProperties>"#;
        let p3 = CoreProperties::parse(with_unknown).unwrap();
        let out3 = p3.to_xml_bytes().unwrap();
        let s3 = std::str::from_utf8(&out3).unwrap();
        assert!(s3.contains(
            "<vendorTag xmlns=\"https://example.invalid/vendor\">opaque-value</vendorTag>"
        ));
    }

    #[test]
    fn rewrites_keep_original_prefixes_declared_and_field_language() {
        // app.xml written with generated prefixes (as some XML libraries do).
        let app_raw = br#"<?xml version="1.0" encoding="UTF-8"?>
<ns0:Properties xmlns:ns0="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties" xmlns:ns1="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"><ns0:Pages>1</ns0:Pages><ns0:Company>Acme</ns0:Company><ns0:HeadingPairs><ns1:vector size="1" baseType="variant"><ns1:variant><ns1:lpstr>Title</ns1:lpstr></ns1:variant></ns1:vector></ns0:HeadingPairs></ns0:Properties>"#;
        let mut app = AppProperties::parse(app_raw).unwrap();
        assert_eq!(app.company.as_deref(), Some("Acme"));
        app.company = None;
        let out = app.to_xml_bytes().unwrap();
        assert_eq!(
            super::super::xml_guard::validate_xml_namespaces(&out),
            Ok(())
        );
        let reparsed = AppProperties::parse(&out).unwrap();
        assert!(reparsed.same_fields(&app));
        assert!(
            std::str::from_utf8(&out)
                .unwrap()
                .contains("<ns0:Pages>1</ns0:Pages>")
        );

        // core.xml with an extra prefix and xml:lang on the title.
        let core_raw = br#"<?xml version="1.0" encoding="UTF-8"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:ns1="http://purl.org/dc/terms/"><dc:title xml:lang="fr-FR">Titre</dc:title><dc:creator>Pat Doe</dc:creator><ns1:contributor>Pat Doe</ns1:contributor></cp:coreProperties>"#;
        let mut core = CoreProperties::parse(core_raw).unwrap();
        core.creator = None;
        let out = core.to_xml_bytes().unwrap();
        assert_eq!(
            super::super::xml_guard::validate_xml_namespaces(&out),
            Ok(())
        );
        let text = std::str::from_utf8(&out).unwrap();
        assert!(text.contains("<dc:title xml:lang=\"fr-FR\">Titre</dc:title>"));
        assert!(text.contains("<ns1:contributor>Pat Doe</ns1:contributor>"));
        assert!(!text.contains("<dc:creator>"));

        // A canonical prefix bound to some other namespace cannot be rewritten safely.
        let clash = br#"<?xml version="1.0"?><ns0:coreProperties xmlns:ns0="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="urn:not-dublin-core"><dc:thing>x</dc:thing></ns0:coreProperties>"#;
        let parsed = CoreProperties::parse(clash).unwrap();
        assert!(matches!(
            parsed.to_xml_bytes(),
            Err(AppError::InvalidProperty(_))
        ));
    }

    #[test]
    fn unreadable_document_dates_get_a_document_specific_message() {
        let year_only = br#"<?xml version="1.0"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dcterms:created xsi:type="dcterms:W3CDTF">2024</dcterms:created></cp:coreProperties>"#;
        let Err(AppError::InvalidProperty(msg)) = CoreProperties::parse(year_only) else {
            panic!("expected InvalidProperty");
        };
        assert!(msg.contains("creation date"));
        assert!(!msg.contains("file system"));
    }

    #[test]
    fn rejects_word_unacceptable_core_xml_variants() {
        // W8: missing xsi:type on dcterms:created
        let missing_xsi = br#"<?xml version="1.0"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dcterms="http://purl.org/dc/terms/"><dcterms:created>2026-12-01T20:14:00Z</dcterms:created></cp:coreProperties>"#;
        assert_eq!(
            CoreProperties::parse(missing_xsi),
            Err(AppError::MalformedPackage)
        );

        // W13: duplicate dc:title
        let dup_title = br#"<?xml version="1.0"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>A</dc:title><dc:title>B</dc:title></cp:coreProperties>"#;
        assert_eq!(
            CoreProperties::parse(dup_title),
            Err(AppError::MalformedPackage)
        );

        // W14: non-numeric cp:revision
        let bad_rev = br#"<?xml version="1.0"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"><cp:revision>abc</cp:revision></cp:coreProperties>"#;
        assert!(matches!(
            CoreProperties::parse(bad_rev),
            Err(AppError::InvalidProperty(_))
        ));
    }

    #[test]
    fn app_properties_preserves_unknown_children_verbatim() {
        let raw = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"
  xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
  <Template>Normal.dotm</Template>
  <TotalTime>42</TotalTime>
  <Pages>5</Pages>
  <Company>Northwind Lab</Company>
  <CustomStat>keep-me</CustomStat>
</Properties>"#;
        let mut app = AppProperties::parse(raw).unwrap();
        assert_eq!(app.company.as_deref(), Some("Northwind Lab"));
        assert_eq!(app.total_time, Some(42));
        app.company = None;
        app.total_time = Some(0);
        let out = app.to_xml_bytes().unwrap();
        let text = std::str::from_utf8(&out).unwrap();
        assert!(text.contains("<Pages>5</Pages>"));
        assert!(text.contains("<CustomStat>keep-me</CustomStat>"));
        assert!(!text.contains("Northwind Lab"));
        assert!(text.contains("<TotalTime>0</TotalTime>"));
    }

    #[test]
    fn content_types_prunes_overrides_case_insensitively() {
        let raw = br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/comments.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"/>
</Types>"#;
        let mut ct = ContentTypes::parse(raw).unwrap();
        assert_eq!(
            ct.content_type_for("word/document.xml"),
            Some(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"
            )
        );
        assert!(ct.retain_overrides(|name| !name.eq_ignore_ascii_case("/word/Comments.xml")));
        assert!(!ct.retain_overrides(|_| true));
        let out = ct.to_xml_bytes().unwrap();
        let text = std::str::from_utf8(&out).unwrap();
        assert!(!text.contains("comments.xml"));
        assert!(text.contains("document.xml"));
    }

    #[test]
    fn content_type_lookup_prefers_the_decoded_part_name() {
        let raw = br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/w/a%20b.xml" ContentType="type/x"/>
</Types>"#;
        let ct = ContentTypes::parse(raw).unwrap();
        assert_eq!(ct.content_type_for("w/a b.xml"), Some("type/x"));
        assert_eq!(ct.content_type_for("w/A%20B.xml"), Some("type/x"));
        assert_eq!(ct.content_type_for("w/other.xml"), Some("application/xml"));

        // "/w/a%2520b.xml" decodes to the entry "w/a%20b.xml", which wins over the written form
        // of "/w/a%20b.xml".
        let both = br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Override PartName="/w/a%20b.xml" ContentType="type/x"/>
  <Override PartName="/w/a%2520b.xml" ContentType="type/y"/>
</Types>"#;
        let ct = ContentTypes::parse(both).unwrap();
        assert_eq!(ct.content_type_for("w/a%20b.xml"), Some("type/y"));
        assert_eq!(ct.content_type_for("w/a b.xml"), Some("type/x"));
    }
}
