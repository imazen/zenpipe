use super::*;

#[cfg(test)]
mod auto_format_tests {
    use super::*;

    fn still_media(has_alpha: bool) -> MediaEnvelope {
        MediaEnvelope {
            kind: MediaKind::Still,
            image_format: Some(ImageFormat::Jpeg),
            #[cfg(feature = "media")]
            container: None,
            width: 640,
            height: 480,
            has_alpha,
            frame_count: Some(1),
            orientation: Orientation::Identity,
            has_gain_map: false,
            has_non_video_tracks: false,
        }
    }

    fn prefs(formats: &[ImageFormat]) -> FormatPreferences {
        FormatPreferences::ordered(formats.iter().copied()).unwrap()
    }

    fn auto(p: &FormatPreferences, effort: Effort) -> OutputIntent {
        OutputIntent::new(TargetFormat::Auto(p.clone())).with_effort(effort)
    }

    const WEB: [ImageFormat; 5] = [
        ImageFormat::Avif,
        ImageFormat::Jxl,
        ImageFormat::WebP,
        ImageFormat::Jpeg,
        ImageFormat::Png,
    ];

    #[test]
    fn fast_effort_prefers_cheap_encoders_in_caller_order() {
        let p = prefs(&WEB);
        let order = p.resolve_for(&auto(&p, Effort::Fast), &still_media(false));
        assert_eq!(
            order,
            vec![
                ImageFormat::WebP,
                ImageFormat::Jpeg,
                ImageFormat::Png,
                ImageFormat::Avif,
                ImageFormat::Jxl,
            ]
        );
    }

    #[test]
    fn balanced_and_thorough_keep_caller_order() {
        let p = prefs(&WEB);
        for effort in [Effort::Balanced, Effort::Thorough] {
            let order = p.resolve_for(&auto(&p, effort), &still_media(false));
            assert_eq!(order, WEB.to_vec(), "{effort:?}");
        }
    }

    #[test]
    fn fast_effort_without_webp_falls_to_jpeg() {
        let p = prefs(&[ImageFormat::Avif, ImageFormat::Jpeg, ImageFormat::Png]);
        let order = p.resolve_for(&auto(&p, Effort::Fast), &still_media(false));
        assert_eq!(order[0], ImageFormat::Jpeg);
    }

    #[test]
    fn slow_only_list_still_resolves_at_fast_effort() {
        let p = prefs(&[ImageFormat::Avif]);
        let order = p.resolve_for(&auto(&p, Effort::Fast), &still_media(false));
        assert_eq!(order, vec![ImageFormat::Avif]);
        let p = prefs(&[ImageFormat::Jxl, ImageFormat::Avif]);
        let order = p.resolve_for(&auto(&p, Effort::Fast), &still_media(false));
        assert_eq!(order, vec![ImageFormat::Jxl, ImageFormat::Avif]);
    }

    #[test]
    fn alpha_demotes_alpha_less_formats_at_every_effort() {
        let p = prefs(&[
            ImageFormat::Avif,
            ImageFormat::Jpeg,
            ImageFormat::WebP,
            ImageFormat::Png,
        ]);
        let fast = p.resolve_for(&auto(&p, Effort::Fast), &still_media(true));
        assert_eq!(
            fast,
            vec![
                ImageFormat::WebP,
                ImageFormat::Png,
                ImageFormat::Avif,
                ImageFormat::Jpeg,
            ]
        );
        let thorough = p.resolve_for(&auto(&p, Effort::Thorough), &still_media(true));
        assert_eq!(
            thorough,
            vec![
                ImageFormat::Avif,
                ImageFormat::WebP,
                ImageFormat::Png,
                ImageFormat::Jpeg,
            ]
        );
    }

    #[test]
    fn flattening_alpha_policy_lifts_the_alpha_requirement() {
        let p = prefs(&[ImageFormat::Jpeg, ImageFormat::Png]);
        let intent = auto(&p, Effort::Fast).with_alpha(AlphaPolicy::FlattenSrgb([255, 255, 255]));
        assert_eq!(
            p.resolve_for(&intent, &still_media(true))[0],
            ImageFormat::Jpeg
        );
    }

    #[test]
    fn lossless_coding_demotes_lossy_only_formats() {
        let p = prefs(&[ImageFormat::Jpeg, ImageFormat::WebP, ImageFormat::Png]);
        let intent = auto(&p, Effort::Fast).with_coding(Coding::Lossless);
        let order = p.resolve_for(&intent, &still_media(false));
        assert_eq!(order[0], ImageFormat::WebP);
        assert_eq!(*order.last().unwrap(), ImageFormat::Jpeg);
    }

    #[test]
    fn animation_demotes_still_only_formats() {
        let p = prefs(&[ImageFormat::Jpeg, ImageFormat::Avif, ImageFormat::Gif]);
        let mut media = still_media(false);
        media.kind = MediaKind::Animation;
        media.frame_count = Some(3);
        let fast = p.resolve_for(&auto(&p, Effort::Fast), &media);
        assert_eq!(fast[0], ImageFormat::Gif);
        assert_eq!(*fast.last().unwrap(), ImageFormat::Jpeg);
        // A poster-frame request is a still and keeps the still ordering.
        let poster = auto(&p, Effort::Fast).with_sequence(SequencePolicy::FirstPresentation);
        assert_eq!(p.resolve_for(&poster, &media)[0], ImageFormat::Jpeg);
    }

    #[test]
    fn every_preferred_format_appears_exactly_once() {
        let p = prefs(&WEB);
        for effort in [Effort::Fast, Effort::Balanced, Effort::Thorough] {
            for alpha in [false, true] {
                let mut order = p.resolve_for(&auto(&p, effort), &still_media(alpha));
                order.sort_by_key(|f| f.mime_type());
                let mut expected = WEB.to_vec();
                expected.sort_by_key(|f| f.mime_type());
                assert_eq!(order, expected);
            }
        }
    }

    #[test]
    fn slow_encoder_class() {
        assert!(is_slow_still_encoder(ImageFormat::Avif));
        assert!(is_slow_still_encoder(ImageFormat::Jxl));
        assert!(is_slow_still_encoder(ImageFormat::Heic));
        for f in [
            ImageFormat::Jpeg,
            ImageFormat::WebP,
            ImageFormat::Png,
            ImageFormat::Gif,
        ] {
            assert!(!is_slow_still_encoder(f), "{f:?}");
        }
    }
}
