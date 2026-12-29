use harn_protocol::v1;

use super::{Answer, scripted_answer};

fn sent(question: v1::input_request::Question) -> Option<v1::answer_input::Answer> {
    let request = v1::InputRequest {
        request_id: "q1".to_string(),
        question: Some(question),
        ..Default::default()
    };
    match scripted_answer(Some(Answer::Select("ship")), 1, &request).command {
        Some(v1::ui_command::Command::AnswerInput(input)) => input.answer,
        _ => None,
    }
}

#[test]
fn a_select_answer_fits_the_question_kind() {
    use v1::answer_input::Answer as Sent;
    use v1::input_request::Question;
    assert_eq!(
        sent(Question::Text(v1::TextQuestion {})),
        Some(Sent::Text("ship".to_string()))
    );
    let option = v1::InputOption {
        value: "1".to_string(),
        label: "Ship".to_string(),
    };
    assert_eq!(
        sent(Question::Select(v1::SelectQuestion {
            options: vec![option]
        })),
        Some(Sent::Select("1".to_string()))
    );
    assert_eq!(
        sent(Question::Select(v1::SelectQuestion {
            options: Vec::new()
        })),
        Some(Sent::Cancelled(true))
    );
}
