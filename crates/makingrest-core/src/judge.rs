//! A visual judge backed by a model that takes images.

use makingrest_models::{Message, ModelProvider, ModelRequest};
use makingrest_perception::{
    Frame, JudgeVerdict, PerceptionError, VisualJudge, judge_prompt, parse_judge_reply,
};

/// Asks a model whether a frame meets a description. The model gets the image and the
/// question in one user message, with no tools, and must answer pass or fail.
pub struct ModelJudge<'a> {
    model: &'a mut dyn ModelProvider,
    name: String,
}

impl<'a> ModelJudge<'a> {
    pub fn new(model: &'a mut dyn ModelProvider) -> Result<Self, PerceptionError> {
        if !model.capabilities().images {
            return Err(PerceptionError::Verify(format!(
                "{} does not take images, so it cannot judge a visual check. Pick a judge model that does",
                model.name()
            )));
        }
        let name = model.name().to_string();
        Ok(Self { model, name })
    }
}

impl VisualJudge for ModelJudge<'_> {
    fn name(&self) -> &str {
        &self.name
    }

    fn judge(&mut self, frame: &Frame, description: &str) -> Result<JudgeVerdict, PerceptionError> {
        self.judge_with_reference(frame, description, None)
    }

    fn judge_with_reference(
        &mut self,
        frame: &Frame,
        description: &str,
        reference: Option<&Frame>,
    ) -> Result<JudgeVerdict, PerceptionError> {
        let mut urls = vec![png_url(frame)?];
        let prompt = match reference {
            Some(reference) => {
                urls.push(png_url(reference)?);
                reference_judge_prompt(description)
            }
            None => judge_prompt(description),
        };
        let request = ModelRequest {
            messages: vec![Message::user_with_images(prompt, urls)],
            tools: Vec::new(),
        };
        let mut last = None;
        for attempt in 0..3 {
            match self.model.complete(&request) {
                Ok(response) => return parse_judge_reply(&response.message.text()),
                Err(e) if e.is_retryable() && attempt < 2 => {
                    std::thread::sleep(crate::agent::retry_wait(&e, attempt + 1));
                    last = Some(e);
                }
                Err(e) => {
                    return Err(PerceptionError::Verify(format!(
                        "the judge model failed: {e}"
                    )));
                }
            }
        }
        Err(PerceptionError::Verify(format!(
            "the judge model failed: {}",
            last.map(|e| e.to_string()).unwrap_or_default()
        )))
    }
}

fn png_url(frame: &Frame) -> Result<String, PerceptionError> {
    use base64::Engine;
    let png = frame.to_png()?;
    Ok(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    ))
}

/// The question when the judge compares the screen with a visual goal image.
pub fn reference_judge_prompt(description: &str) -> String {
    format!(
        "You are checking a screenshot for an automated test. The first image is the current \
         screen. The second image is the visual goal, a reference picture of how the result \
         should look.\n\n\
         Requirement: {description}\n\n\
         Decide whether the screen matches the visual goal. Layout, the elements shown, their \
         wording, and their arrangement matter. Small differences in color, font, size, or \
         spacing do not matter unless the goal clearly depends on them.\n\n\
         Reply with only a JSON object and nothing else: {{\"pass\": true or false, \"reason\": \"one short sentence\"}}"
    )
}
/// A judge that owns its model, for callers that build one just for judging.
pub struct OwnedModelJudge {
    model: Box<dyn ModelProvider>,
    name: String,
}

impl OwnedModelJudge {
    pub fn new(model: Box<dyn ModelProvider>) -> Result<Self, PerceptionError> {
        if !model.capabilities().images {
            return Err(PerceptionError::Verify(format!(
                "{} does not take images, so it cannot judge a visual check. Pick a judge model that does",
                model.name()
            )));
        }
        let name = model.name().to_string();
        Ok(Self { model, name })
    }
}

impl VisualJudge for OwnedModelJudge {
    fn name(&self) -> &str {
        &self.name
    }

    fn judge(&mut self, frame: &Frame, description: &str) -> Result<JudgeVerdict, PerceptionError> {
        self.judge_with_reference(frame, description, None)
    }

    fn judge_with_reference(
        &mut self,
        frame: &Frame,
        description: &str,
        reference: Option<&Frame>,
    ) -> Result<JudgeVerdict, PerceptionError> {
        ModelJudge::new(self.model.as_mut())?.judge_with_reference(frame, description, reference)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use makingrest_models::FakeModel;

    #[test]
    fn a_model_judge_reads_the_reply_and_sends_the_image() {
        let mut model = FakeModel::from_json(
            r#"[{"text": "{\"pass\": false, \"reason\": \"the heading says MakngRest\"}"}]"#,
        )
        .unwrap();
        let frame = Frame::solid(4, 4, [255; 4]);
        let verdict = ModelJudge::new(&mut model)
            .unwrap()
            .judge(&frame, "the heading reads MakingRest")
            .unwrap();
        assert!(!verdict.passed);
        assert!(verdict.reason.contains("MakngRest"));
        let sent = &model.requests()[0];
        assert!(sent.tools.is_empty());
        assert!(sent.messages[0].has_images());
        assert!(
            sent.messages[0]
                .text()
                .contains("the heading reads MakingRest")
        );
    }
}
