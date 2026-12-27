//! What the person typed, with what they attached to it.

use cursor_proto::agent::v1 as agent;

use agent::invocation_context::ide_state::File as IdeFile;

use crate::model::types::{ContentPart, ImageContent, Message};

use super::{escape_xml, message};

/// The message to replay for something the person sent; `None` if there is
/// nothing in it.
pub fn user_message(sent: &agent::UserMessage) -> Option<Message> {
    let context = sent.selected_context.as_ref();
    let images = context.map(images).unwrap_or_default();
    let mut sections = Vec::new();
    let text = sent.text.trim();
    if !text.is_empty() {
        sections.push(format!("<user_query>\n{text}\n</user_query>"));
    }
    if let Some(context) = context {
        sections.extend(ide_state(context));
        sections.extend(selected_files(context));
    }
    let content = sections.join("\n\n").trim().to_string();
    if content.is_empty() && images.is_empty() {
        return None;
    }
    let mut replayed = message("user", content.clone());
    if !images.is_empty() {
        if !content.is_empty() {
            replayed.content_parts.push(ContentPart {
                part_type: "text".into(),
                text: content,
                image: None,
            });
        }
        replayed.content_parts.extend(images);
    }
    Some(replayed)
}

/// The custom commands the person picked. A message of their own, so that
/// history recorded without them still reads as it did.
pub fn cursor_commands_message(sent: &agent::UserMessage) -> Option<Message> {
    let entries: Vec<_> = sent
        .selected_context
        .as_ref()?
        .cursor_commands
        .iter()
        .filter_map(|command| {
            let content = command.content.trim();
            if content.is_empty() {
                return None;
            }
            Some(match command.name.trim() {
                "" => format!("<cursor_command>\n{content}\n</cursor_command>"),
                name => format!(
                    "<cursor_command name=\"{}\">\n{content}\n</cursor_command>",
                    escape_xml(name)
                ),
            })
        })
        .collect();
    (!entries.is_empty()).then(|| {
        let entries = entries.join("\n\n");
        message(
            "user",
            format!("<cursor_commands>\n{entries}\n</cursor_commands>"),
        )
    })
}

fn path_attributes(path: &str, relative_path: Option<&str>) -> Vec<String> {
    let relative_path = relative_path.unwrap_or_default();
    [("path", path), ("relative_path", relative_path)]
        .into_iter()
        .filter(|(_, value)| !value.trim().is_empty())
        .map(|(name, value)| format!("{name}=\"{}\"", escape_xml(value)))
        .collect()
}

fn ide_files(tag: &str, files: &[IdeFile]) -> Option<String> {
    let entries: Vec<_> = files
        .iter()
        .filter_map(|file| {
            let mut attributes = path_attributes(&file.path, file.relative_path.as_deref());
            if let Some(cursor) = &file.cursor_position
                && cursor.line > 0
            {
                attributes.push(format!("cursor_line=\"{}\"", cursor.line));
            }
            if file.total_lines > 0 {
                attributes.push(format!("total_lines=\"{}\"", file.total_lines));
            }
            (!attributes.is_empty()).then(|| format!("<file {} />", attributes.join(" ")))
        })
        .collect();
    (!entries.is_empty()).then(|| format!("<{tag}>\n{}\n</{tag}>", entries.join("\n")))
}

/// The files open in the editor.
fn ide_state(context: &agent::SelectedContext) -> Option<String> {
    use agent::invocation_context::Data;

    let Some(Data::IdeState(state)) = &context.invocation_context.as_ref()?.data else {
        return None;
    };
    let sections: Vec<_> = [
        ide_files("visible_files", &state.visible_files),
        ide_files("recently_viewed_files", &state.recently_viewed_files),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!sections.is_empty()).then(|| sections.join("\n\n"))
}

fn selected_files(context: &agent::SelectedContext) -> Option<String> {
    let entries: Vec<_> = context
        .files
        .iter()
        .filter(|file| !file.content.trim().is_empty())
        .filter_map(|file| {
            let attributes = path_attributes(&file.path, file.relative_path.as_deref());
            (!attributes.is_empty())
                .then(|| format!("<file {}>\n{}\n</file>", attributes.join(" "), file.content))
        })
        .collect();
    (!entries.is_empty()).then(|| {
        let entries = entries.join("\n\n");
        format!("<selected_files>\n{entries}\n</selected_files>")
    })
}

fn images(context: &agent::SelectedContext) -> Vec<ContentPart> {
    use agent::selected_image::DataOrBlobId;

    context
        .selected_images
        .iter()
        .filter_map(|image| {
            let data = match &image.data_or_blob_id {
                Some(DataOrBlobId::Data(data)) => data.clone(),
                Some(DataOrBlobId::BlobIdWithData(blob)) => blob.data.clone(),
                _ => Vec::new(),
            };
            let path = image.path.trim();
            (!data.is_empty() || !path.is_empty()).then(|| ContentPart {
                part_type: "image".into(),
                text: String::new(),
                image: Some(ImageContent {
                    mime_type: image.mime_type.trim().into(),
                    path: path.into(),
                    data,
                }),
            })
        })
        .collect()
}
