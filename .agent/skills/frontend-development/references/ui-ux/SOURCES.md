# Nguồn của bộ UI-UX

Truy cập 2026-12-22. Tầng theo `.agent/knowledge/README.md`: T0 mã repo, T1 đặc tả, T2 tài liệu chính thức của design system hoặc thư viện, T3 chuyên gia (chỉ là đầu mối, quy tắc phải có phép đo máy hoặc nguồn T1/T2 đi kèm).
Nội dung video chỉ ghi khi đọc được transcript; không đọc được thì không trích.

## Nghiên cứu người dùng (T2)
- S01 https://www.nngroup.com/articles/response-times-3-important-limits/
- S02 https://www.nngroup.com/articles/progress-indicators/
- S03 https://www.nngroup.com/articles/skeleton-screens/
- S04 https://www.nngroup.com/articles/empty-state-interface-design/
- S05 https://www.nngroup.com/articles/error-message-guidelines/
- S06 https://www.nngroup.com/articles/errors-forms-design-guidelines/
- S07 https://www.nngroup.com/articles/toggle-switch-guidelines/
- S08 https://www.nngroup.com/articles/confirmation-dialog/
- S09 https://www.nngroup.com/articles/user-mistakes
- S10 https://www.nngroup.com/articles/complex-application-design/
- S11 https://www.nngroup.com/articles/data-tables/
- S12 https://www.nngroup.com/articles/button-states-communicate-interaction
- S13 https://www.nngroup.com/articles/listbox-dropdown/
- S14 https://www.nngroup.com/articles/required-fields/

## Đặc tả W3C (T1)
- S20 https://www.w3.org/WAI/WCAG22/Understanding/target-size-minimum.html
- S21 https://www.w3.org/WAI/WCAG22/Understanding/focus-not-obscured-minimum.html
- S22 https://www.w3.org/WAI/WCAG22/Understanding/non-text-contrast.html
- S23 https://www.w3.org/WAI/WCAG22/Understanding/reflow.html
- S26 https://www.w3.org/TR/WCAG22/#parsing
- S27 https://www.w3.org/WAI/WCAG22/Techniques/css/C39
- S30 https://www.w3.org/WAI/ARIA/apg/patterns/dialog-modal/
- S31 https://www.w3.org/WAI/ARIA/apg/patterns/menu-button/
- S33 https://www.w3.org/WAI/ARIA/apg/patterns/combobox/examples/combobox-select-only
- S35 https://www.w3.org/WAI/ARIA/apg/patterns/tooltip
- S36 https://www.w3.org/WAI/ARIA/apg/patterns/table/examples/sortable-table
- S112 https://html.spec.whatwg.org/multipage/form-elements.html#the-button-element
- S113 https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum.html
- S114 https://www.w3.org/WAI/WCAG22/Understanding/language-of-page.html

## Design system (T2)
- S40 https://www.carbondesignsystem.com/building-blocks/core/patterns/dialogs
- S41 https://carbondesignsystem.com/building-blocks/foundations/motion/overview
- S42 https://www.carbondesignsystem.com/building-blocks/core/components/data-table/guidelines
- S43 https://www.carbondesignsystem.com/building-blocks/core/patterns/disabled-states
- S44 https://www.carbondesignsystem.com/building-blocks/core/components/text-input/specifications
- S50 https://design-system.service.gov.uk/components/button/
- S51 https://design-system.service.gov.uk/components/error-summary/
- S52 https://design-system.service.gov.uk/patterns/validation/
- S53 https://design-system.service.gov.uk/components/radios
- S56 https://design-system.service.gov.uk/patterns/question-pages/
- S60 https://design.gitlab.com/patterns/destructive-actions/
- S61 https://design.gitlab.com/components/button#order
- S62 https://design.gitlab.com/patterns/saving-and-feedback/
- S63 https://design.gitlab.com/components/toast/
- S66 https://atlassian.design/components/inline-edit/usage
- S67 https://polaris-react.shopify.com/components/deprecated/toast
- S68 https://shopify.dev/docs/apps/build/app-home/migrate-from-polaris-react/select-all-actions
- S69 https://developer.apple.com/design/human-interface-guidelines/toggles
- S70 https://developer.apple.com/design/human-interface-guidelines/alerts
- S72 https://www.sap.com/design-system/fiori-design-web/v1-148/foundations/best-practices/global-patterns/object-handling/draft-handling
- S74 https://www.lightningdesignsystem.com/2e1ef8501/p/805bbe-display-density
- S102 https://m3.material.io/styles/motion/easing-and-duration/tokens-specs
- S110 https://learn.microsoft.com/en-us/windows/apps/develop/ui/controls/toggles

## Thư viện và nền tảng web (T2)
- S77 https://www.radix-ui.com/primitives/docs/components/tooltip (T0 xác nhận: `delayDuration` 700, `skipDelayDuration` 300 trong `@radix-ui/react-tooltip` 1.2.8)
- S80 https://web.dev/articles/inp
- S81 https://web.dev/articles/optimize-inp
- S82 https://web.dev/articles/optimize-long-tasks
- S83 https://web.dev/cls
- S84 https://web.dev/articles/animations-and-performance
- S85 https://developer.mozilla.org/en-US/docs/Web/CSS/@media/prefers-reduced-motion
- S88 https://react.dev/reference/react/useTransition
- S90 https://tanstack.com/query/latest/docs/framework/react/guides/placeholder-query-data
- S92 https://tanstack.com/query/latest/docs/framework/react/guides/optimistic-updates
- S104 https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Intl/Collator
- S105 https://raw.githubusercontent.com/dequelabs/axe-core/v4.14.0/lib/rules/target-size.json
- S111 https://www.w3.org/International/articles/article-text-size/index.en

## Chuyên gia (T3, chỉ đầu mối)
- S93 https://raw.githubusercontent.com/emilkowalski/skills/main/skills/review-animations/STANDARDS.md
- S94 https://emilkowal.ski/ui/you-dont-need-animations
- S95 https://vercel.com/design/guidelines
- S96 https://interfaces.rauno.me/
- S97 https://adamsilver.io/blog/the-problem-with-disabled-buttons-and-what-to-do-instead/
- S98 https://adamsilver.io/blog/can-you-make-toast-messages-accessible/
- S99 https://www.joshwcomeau.com/react/prefers-reduced-motion/
- S100 https://refactoringui.com/
- S109 https://lawsofux.com/doherty-threshold/index.md

## Nguồn mâu thuẫn và lựa chọn
| Chủ đề | Bên A | Bên B | Cogain chọn |
| --- | --- | --- | --- |
| Thời điểm validate | GOV.UK: khi submit [S52] | NN/g: inline khi rời trường [S06] | Submit cho cả form, kiểm định dạng cục bộ cho trường phức tạp (`UX-FRM-10`) |
| Đánh dấu trường | GOV.UK: đánh dấu trường tùy chọn [S52] | NN/g: đánh dấu `*` trường bắt buộc [S14] | `*` vì form ERP đa số bắt buộc (`UX-FRM-06`) |
| Hoàn tác trong toast | Gmail | GitLab, Adam Silver: không đặt hành động trong toast [S63][S98] | Không hành động trong toast (`UX-FBK-04`) |
| Thời lượng chuyển động | Material 3: token long tới 600ms [S102] | Carbon tới slow-01 400ms cho UI [S41]; Emil dưới 300ms [S93] | Tối đa 400ms, cấm từ 500ms (`UX-MOT-01`) |
| Ngưỡng control | NN/g mốc 5/15 [S13] | Cogain 5/30 | Giữ 5/30, mốc 30 là `[INFERENCE]` (`UX-CBX-04`) |
| Ngưỡng phản hồi | Doherty 400ms (T3) [S109] | NN/g 0.1/1/10 giây [S01]; INP 200ms [S80] | NN/g cho chỉ báo, INP cho tương tác |
| Phạm vi chọn tất cả | Helios: toàn tập dữ liệu | Shopify: chọn phạm vi tường minh [S68] | Tường minh (`UX-TBL-06`) |
| Mật độ | SLDS mặc định comfy [S74] | Carbon và lưới ERP compact [S44] | Compact cho bảng (cây 8 trong decisions) |
| Tương phản | APCA (bản nháp WCAG 3) | WCAG 2.2 tỉ lệ 4.5:1 và 3:1 | WCAG 2.2 chặn, APCA là tín hiệu (`UX-A11Y-03`) |
| Vùng bấm | Apple, WCAG AAA 44px | WCAG 2.5.8 AA 24px [S20] | 24px cho desktop (`UX-A11Y-01`) |
| Một câu hỏi mỗi trang | GOV.UK [S56] | NN/g ứng dụng phức tạp [S10] | Không dùng cho người dùng thành thạo (`UX-ERP-06`) |
| Skeleton hay spinner | NN/g: skeleton cho tải toàn trang [S03] | Viget: spinner cho tải ngắn | Skeleton chỉ lần tải đầu, tải lại giữ dữ liệu (`UX-TBL-09`) |

## Không lấy được, không trích
- Transcript React Conf về transitions, Config 2026 "Dense by design", Google I/O về View Transitions: không có bản đọc được.
- Polaris IndexTable đầy đủ, quy tắc gốc của Brad Frost, Oracle Redwood density, SAP messaging (trang 404).
- WWDC18 803 (Designing Fluid Interfaces) chỉ đọc được 703/1436 dòng transcript qua asciiwwdc; không trích thành quy tắc.

## Bổ sung theo hướng "cách nghĩ" (truy cập 2026-12-22)
- S120 https://www.nngroup.com/articles/modal-nonmodal-dialog/ (Fessenden, NN/g 2017)
- S121 https://www.carbondesignsystem.com/building-blocks/core/components/toggle/guidelines
- S122 https://alistapart.com/article/neveruseawarning/ (Aza Raskin; đọc một phần, chỉ dùng luận điểm chính)
- S123 https://mattstromawn.com/writing/ui-density/ (Matt Ström-Awn 2024)
- S124 https://www.nngroup.com/articles/usability-heuristics-complex-applications/ (Kate Kaplan, NN/g 2021)
- S125 https://www.nngroup.com/articles/ten-usability-heuristics/ (Nielsen, rà soát 2024)
- S126 https://alistapart.com/article/inline-validation-in-web-forms/ (Wroblewski 2009; n = 22, một nghiên cứu)
- S127 https://static.lukew.com/MIX10_WebForms_Lukew_03152010.pdf (Wroblewski, slide MIX10 2010)
- S128 https://jnd.org/preface-design-of-everyday-things-revised-edition/ (Norman; chỉ đọc lời tựa)
- S129 https://www.uie.com/wp-assets/transcripts/great_time_to_be_a_ux_designer.html (Spool, transcript 2013)
- S130 https://jmspool.medium.com/experience-rot-2061259b2a30 (Spool 2018)
- S131 https://designmanifestos.org/dieter-rams-ten-principles-for-good-design/ (Rams, bản tổng hợp T3; chưa đọc trang Vitsoe)
- S132 https://rauno.me/craft/interaction-design (Rauno Freiberg 2023)
- S133 https://emilkowal.ski/ui/building-a-toast-component (Emil Kowalski, Sonner)
- S134 https://www.radix-ui.com/primitives/docs/overview/introduction
- S135 https://ui.shadcn.com/docs
- S136 http://provide.smashingmagazine.com/design-systems-chapter-2.pdf (Kholmatova, Design Systems ch. 2, bản 2017)
- S137 https://www.gov.uk/guidance/government-design-principles
- S138 https://www.carbondesignsystem.com/building-blocks/core/components/data-table/guidelines

## Mâu thuẫn tư duy đã chốt cho Cogain
| Chủ đề | Phía A | Phía B | Cogain chọn |
| --- | --- | --- | --- |
| Xác nhận | Raskin: hoàn tác thay cảnh báo [S122] | Nielsen: confirm cho việc hiếm [S08] | Theo mức đảo lại được (cây 3) |
| Khóa nút | Silver: đừng khóa [S97] | Carbon: khóa khi thiếu điều kiện [S43] | Form chưa hợp lệ để bật; thiếu điều kiện dữ liệu khóa có lý do |
| Toast | Silver: bỏ [S98] | Emil: làm tốt hơn [S133] | Chỉ xác nhận, không lỗi, không nút |
| Tối giản | Nielsen heuristic 8 [S125] | Kaplan, Ström: mật độ cho chuyên gia [S124][S123] | Dày khi quét, thoáng khi quyết định |
| Lưu tại chỗ | Atlassian: lưu khi rời ô [S66] | Pajamas: lưu thủ công [S62] | Không bao giờ cho ô tiền |

## Không lấy được (đợt "cách nghĩ")
- Brad Frost (URL 404), Nathan Curtis (eightshapes.com trả nội dung lạ, Medium timeout), Dan Mall (chỉ trích qua sách Kholmatova), Polaris, Carbon "productive vs expressive": không rút nguyên tắc.
- Pedro Duarte "So You Think You Can Build A Dropdown?", Ricky Hanlon "Async React", Config 2026 "Dense by design": không có transcript, `[INFERENCE]`, không dùng.
- NN/g toggle (S07) chỉ đọc metadata; Smashing "Hidden vs Disabled" thân bài bị cắt; NN/g information density 404.

## Nguồn Design Engineering, Craft Labs & Chuyển động thực chiến (truy cập 2026-12-24)
Chuẩn kiến trúc áp dụng tại Cogain xem [motion-craft.md](motion-craft.md). Các nguồn T3 chỉ là đầu mối trực quan & bóc tách kỹ thuật; trước khi đưa vào `frontend/shared/**` bắt buộc lọc qua 5 Cổng tiền kiểm và đo CDP thực tế (`#app-scale` 70/100/150%, trang ~1,800 node, `prefers-reduced-motion`).

### Nền tảng Web Motion & Headless Architecture (T1/T2)
- S140 https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/Values/easing-function/linear (T1/T2: CSS `linear()` mô phỏng lò xo tất định khi biết trước đích, thay lò xo JS)
- S141 https://web-platform-dx.github.io/web-features-explorer/features/starting-style (T1/T2: `@starting-style` cho hiệu ứng vào thuần CSS; Radix `Presence` vẫn giữ hiệu ứng ra)
- S142 https://developer.mozilla.org/en-US/docs/Web/API/Web_Animations_API (T1/T2: WAAPI `element.animate()` cho chuyển động ngắt giữa chừng, đảo chiều trên 1 đồng hồ duy nhất)
- S143 https://web-platform-dx.github.io/web-features-explorer/features/scroll-driven-animations (T1/T2: Scroll-driven animations — chỉ dùng làm lớp tăng cường như bóng mép khi cuộn bảng)
- S144 https://web-platform-dx.github.io/web-features-explorer/features/anchor-positioning (T1/T2: CSS Anchor Positioning — chưa dùng làm nền vì Radix Popper đã định vị ổn định trong `#app-scale`)
- S145 https://web.dev/blog/same-document-view-transitions-are-now-baseline-newly-available (T1/T2: Same-document View Transitions — chưa dùng vì repo đang khóa `react@19.2.4`)
- S146 https://base-ui.com/react/handbook/animation (T2: Base UI Animation Handbook — mẫu `[data-starting-style]`/`[data-ending-style]` và vòng đời unmount sạch)
- S147 https://motion.dev/docs/radix (T2: Tích hợp Radix + Motion `forceMount`/`Presence` — dùng để đối chiếu tránh 2 chủ thể quản lý unmount)

### Design Engineering Craft Labs & Thư viện Micro-Interaction Copy-Paste (T3, đầu mối trực quan + bóc tách qua bộ lọc CDP)
- S150 https://bencho.dev/blocks & https://github.com/cabralorenzo/bencho (44 MIT blocks + chú thích lý do thiết kế; Pro có giấy phép riêng)
- S151 https://motion-primitives.com (Ibelick — micro-interactions gọn cho app thật; tham chiếu timing/pattern rồi port sang CSS/WAAPI thuần)
- S152 https://animate-ui.com (chuyển động vào/ra trên Radix/Base UI/React Aria)
- S153 https://transitions.dev/library (micro-transitions đổi kích thước/đổi số; rà soát layout cost trước khi dùng)
- S154 https://number-flow.barvian.me (Max Barvian — số cuộn động `Intl.NumberFormat`; cấm dùng trên bảng ERP dày hoặc thanh chọn hàng loạt)
- S155 https://lucide-animated.com (`pqoqubbw/icons` — 350+ icon Lucide có chuyển động tinh tế; chỉ dùng cho phản hồi hiếm, không lặp trên mọi dòng bảng)
- S156 https://kibo-ui.com, https://21st.dev, https://skiper-ui.com, https://smoothui.dev, https://cult-ui.com, https://kokonutui.com (kho tiện ích copy-paste chuẩn shadcn — chỉ lấy tiện ích thực dụng, lọc bỏ hiệu ứng marketing nặng)
- S157 https://userinterface.wiki, https://devouringdetails.com, https://animations.dev, https://tympanus.net/codrops (cẩm nang tiểu tiết giao diện, vật lý chuyển động & demo CSS/SVG mở)

### Kho lưu trữ Video Micro-Interaction & Sản phẩm năng suất cao (T3)
- S160 https://designspells.com (micro-interaction thực tế từ Linear, Stripe, Raycast, Apple, Notion)
- S161 https://regards.design, https://uisources.com, https://save.design (video chuyển động phân loại theo trigger & nhận diện stack)
- S162 https://refero.design, https://mobbin.com, https://pageflows.com (luồng SaaS/Web thực tế nhiều bước; `pageflows.com` đã gộp `screenlane.com`)
- S163 https://linear.app/blog/invisible-details (Linear context menu, submenu safe-triangle & tương tác năng suất cao)

## Bảng quyết định Craft vs Hiệu năng ERP
Tham chiếu đầy đủ: [motion-craft.md](motion-craft.md).

| Hạng mục | Quyết định tại Cogain | Lý do kỹ thuật & bằng chứng |
| --- | --- | --- |
| Phụ thuộc thư viện (`0-dependency` vs `motion/react`) | **Giữ 0-dependency** (CSS + `linear()` + `@starting-style` + WAAPI + `rAF` ghi thẳng DOM/SVG ref) | Lỗi kiểm toán tĩnh nằm ở sự kiện pointer, vòng đời unmount và đồng bộ dữ liệu React; `AnimatePresence` còn dễ tạo chủ thể unmount thứ hai cạnh Radix `Presence`. Chỉ mở lại khi >= 3 màn cần `layoutId` xuyên cây hoặc kéo-thả có quán tính. |
| `setState` / `setFrame` trong `requestAnimationFrame` | **Bỏ / Cấm** (`FB-2403a-no-raf-setframe-react-loop`) | Gây 60fps React re-render trên bảng ~1,800 node (như `BudgetDonut`/`Seek` gốc). Bắt buộc ghi thẳng qua DOM/SVG `ref` và bước lò xo cố định. |
| `backdrop-blur` trên bảng cuộn / thanh hàng loạt | **Bỏ** | Tốn GPU composite/paint liên tục khi cuộn bảng lớn ERP; dùng nền đặc mờ hoặc viền semantic sạch. |
| Lắng nghe `pointermove` toàn cục không giới hạn | **Bỏ** (chỉ gắn khi đang kéo/resize và dọn sạch khi `pointerup`/`cancel`/`blur`) | Tránh chạy handler ở mọi di chuyển chuột trên màn dữ liệu dày; không đổi style/layout trên phần tử ngoài vùng tương tác. |
| Top layer gốc (`popover=`, `<dialog>.showModal()`) | **Bỏ / Cấm** (`FB-2403b-no-native-top-layer-in-shared-ui`) | Top layer thoát khỏi `transform: scale()` của `#app-scale`, khiến overlay bật `100%` trên màn đang co `70%`. Bắt buộc dùng Radix Portal `getPortalContainer()`. |
| Bàn phím & thao tác lặp tần suất cao | **`0ms` (Tầng 0)** (`UX-MOT-07`) | Học Raycast/Linear: hover dòng, sắp xếp, phân trang, mở menu bằng phím không chạy animation; overlay chuột `<= 250ms` (tối đa `400ms`, `UX-MOT-01`). |
