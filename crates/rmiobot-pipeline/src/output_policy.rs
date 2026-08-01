use rand::Rng;
use rmiobot_config::PerformanceConfig;
use rmiobot_core::{ChatType, ReplyDeliveryMode};

pub fn resolve_output_mode(chat_type: ChatType, perf: &PerformanceConfig) -> &'static str {
    let mode = perf.group_output_mode.trim().to_lowercase();
    if mode == "stream" {
        return "stream";
    }
    if mode == "multi" {
        return "multi";
    }
    if chat_type.is_group_like() {
        "multi"
    } else {
        "stream"
    }
}

pub fn split_output_segments(text: &str, max_messages: Option<usize>) -> Vec<String> {
    let limit = max_messages.unwrap_or(7);
    let content = text.trim();
    if content.is_empty() {
        return Vec::new();
    }

    let mut parts: Vec<String> = content
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();

    if parts.is_empty() {
        parts.push(content.to_string());
    }

    if parts.len() <= limit {
        return parts;
    }

    let mut merged: Vec<String> = parts[..limit - 1].to_vec();
    let tail = parts[limit - 1..].join("\n\n");
    merged.push(tail);
    merged
}

pub fn segment_delay_seconds<R: Rng + ?Sized>(
    segment: &str,
    perf: &PerformanceConfig,
    rng: &mut R,
) -> f64 {
    let base = rng.random_range(perf.output_delay_min_sec..=perf.output_delay_max_sec);
    let per_char = perf.output_delay_per_char.max(1) as f64;
    base + segment.len() as f64 / per_char
}

pub fn compute_segment_delays<R: Rng + ?Sized>(
    segments: &[String],
    perf: &PerformanceConfig,
    rng: &mut R,
) -> Vec<f64> {
    segments
        .iter()
        .map(|s| segment_delay_seconds(s, perf, rng))
        .collect()
}

pub struct PresentPlan {
    pub mode: &'static str,
    pub segments: Vec<String>,
    pub delays: Vec<f64>,
    pub delivery_mode: ReplyDeliveryMode,
}

pub fn plan_text_delivery(
    response_text: &str,
    chat_type: ChatType,
    delivery_mode: ReplyDeliveryMode,
    perf: &PerformanceConfig,
    rng: &mut impl Rng,
) -> PresentPlan {
    if delivery_mode == ReplyDeliveryMode::StreamAlreadySent {
        return PresentPlan {
            mode: "stream",
            segments: Vec::new(),
            delays: Vec::new(),
            delivery_mode,
        };
    }

    let mode = resolve_output_mode(chat_type, perf);
    if mode != "multi" {
        return PresentPlan {
            mode,
            segments: vec![response_text.to_string()],
            delays: Vec::new(),
            delivery_mode,
        };
    }

    let segments = split_output_segments(response_text, Some(perf.output_max_messages));
    if segments.len() <= 1 {
        return PresentPlan {
            mode,
            segments,
            delays: Vec::new(),
            delivery_mode,
        };
    }

    let delays = compute_segment_delays(&segments, perf, rng);
    PresentPlan {
        mode,
        segments,
        delays,
        delivery_mode,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::SeedableRng;

    fn perf() -> PerformanceConfig {
        PerformanceConfig::default()
    }

    #[test]
    fn split_output_segments_golden() {
        let text = "a\n\nb\n\nc\n\nd\n\ne\n\nf\n\ng\n\nh";
        let parts = split_output_segments(text, Some(7));
        assert_eq!(parts.len(), 7);
        assert!(parts.last().unwrap().contains('h'));
    }

    #[test]
    fn split_empty_returns_empty() {
        assert!(split_output_segments("", None).is_empty());
        assert!(split_output_segments("   ", None).is_empty());
    }

    #[test]
    fn split_single_paragraph() {
        let parts = split_output_segments("hello world", None);
        assert_eq!(parts, vec!["hello world"]);
    }

    #[test]
    fn split_merges_tail_when_over_limit() {
        let text = "1\n\n2\n\n3\n\n4\n\n5";
        let parts = split_output_segments(text, Some(3));
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], "1");
        assert_eq!(parts[1], "2");
        assert!(parts[2].contains('5'));
    }

    #[test]
    fn delay_math_without_sleep() {
        let mut rng = StdRng::seed_from_u64(42);
        let segment = "hello";
        let delay = segment_delay_seconds(segment, &perf(), &mut rng);
        assert!(delay >= perf().output_delay_min_sec);
        assert!(delay <= perf().output_delay_max_sec + segment.len() as f64 / 600.0);
    }

    #[test]
    fn delay_scales_with_segment_length() {
        let mut rng = StdRng::seed_from_u64(1);
        let short = segment_delay_seconds("a", &perf(), &mut rng);
        let mut rng2 = StdRng::seed_from_u64(1);
        let long = segment_delay_seconds("a".repeat(600).as_str(), &perf(), &mut rng2);
        assert!(long > short);
    }

    #[test]
    fn group_defaults_to_multi_mode() {
        assert_eq!(resolve_output_mode(ChatType::Supergroup, &perf()), "multi");
        assert_eq!(resolve_output_mode(ChatType::Private, &perf()), "stream");
    }

    #[test]
    fn present_plan_multi_segments() {
        let mut rng = StdRng::seed_from_u64(99);
        let text = "a\n\nb\n\nc";
        let plan = plan_text_delivery(
            text,
            ChatType::Supergroup,
            ReplyDeliveryMode::MultiSegment,
            &perf(),
            &mut rng,
        );
        assert_eq!(plan.segments.len(), 3);
        assert_eq!(plan.delays.len(), 3);
    }
}
