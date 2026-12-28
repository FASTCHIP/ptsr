use super::*;

pub(super) fn status(lane: &Lane, ru: &str, en: &str) -> Result<()> {
    if stopped(lane) {
        return Err(Fault::Cancelled.into_error(lane));
    }
    let event = lane.state(Stage::Connecting, lane.text(ru, en));
    match lane.bus.0.try_send(event) {
        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
            bail!(lane.text("Окно подключения закрыто.", "Connection window closed."))
        }
        _ => Ok(()),
    }
}

pub(super) fn fault(lane: &Lane, fault: Fault) -> String {
    let detail = match fault {
        Fault::Cancelled => lane.text(
            "Подключение через шлюз отменено.",
            "Gateway connection cancelled.",
        ),
        Fault::RouteDeclined => lane.text(
            "Маршрут через шлюз отклонён.",
            "Gateway route declined.",
        ),
        Fault::LoginDeclined => lane.text(
            "Вход на шлюз отклонён. Канал к цели не открывался.",
            "Gateway sign-in declined. No channel to the target was opened.",
        ),
        Fault::AuthUnavailable(api) => {
            let reason = ptsr_model::rdp::gateway::pin_consent_limitation(lane.lang);
            lane.text(
                &format!("Не настроен отдельный вход RD Gateway: {api}. {reason} Вход не выполнялся, цель не открывалась."),
                &format!("Separate RD Gateway sign-in is not configured: {api}. {reason} No sign-in or target access was attempted."),
            )
        }
        Fault::ClientValidationConfig => lane.text(
            "Неверные настройки клиента для проверки сертификата шлюза.",
            "Invalid client configuration for gateway certificate validation.",
        ),
        Fault::UnsupportedFeature => lane.text(
            "Библиотека не поддерживает требуемую функцию RD Gateway.",
            "Library does not support the required RD Gateway feature.",
        ),
        Fault::PolicyUnsupported => lane.text(
            "Клиент не может обеспечить условия туннеля RD Gateway. Сеанс RDP не запущен.",
            "Cannot enforce RD Gateway tunnel policy. RDP session not started.",
        ),
        Fault::ConsentRequired => lane.text(
            "Шлюз запросил дополнительное согласие. Оно не предоставлено.",
            "Gateway requested additional consent. It was not granted.",
        ),
        Fault::UnsupportedAuth => lane.text(
            "Способ входа на шлюз не поддерживается.",
            "Gateway sign-in method is not supported.",
        ),
        Fault::KerberosPolicy => lane.text(
            "RD Gateway: в Linux выберите MIT Kerberos отдельно для шлюза и для NLA цели. Нужны полные DNS-имена и пользователь@ДОМЕН. Без NTLM и прямого подключения.",
            "RD Gateway: on Linux select MIT Kerberos separately for gateway and target NLA. Use DNS FQDNs and user@REALM. No NTLM or direct fallback.",
        ),
        Fault::KerberosUnconfirmed => lane.text(
            "RD Gateway: взаимная проверка Kerberos для HTTP OUT и IN не подтверждена. Проверьте имя, KDC и привязку TLS. Вход на цель не выполнялся.",
            "RD Gateway: mutual Kerberos authentication for HTTP OUT and IN was not confirmed. Check the name, KDC and TLS binding. No target sign-in attempted.",
        ),
        Fault::TransportUnavailable(api) => lane.text(
            &format!("Публичный API канала RD Gateway недоступен: {api}. Канал к цели не открывался."),
            &format!("Public RD Gateway transport API unavailable: {api}. No channel to the target was opened."),
        ),
        Fault::GatewayTrust => lane.text(
            "Не подтверждены имя или сертификат RD Gateway. Вход на цель не выполнялся.",
            "RD Gateway name or certificate not verified. No target sign-in attempted.",
        ),
        Fault::RouteDenied => lane.text(
            "Шлюз отклонил запрос (HTTP 403).",
            "The gateway rejected the request (HTTP 403).",
        ),
        Fault::LoginMode => lane.text(
            "Провайдер не подтвердил обязательный отдельный вход на шлюз. Вход на цель не выполнялся.",
            "The provider did not confirm the required separate gateway sign-in. No target sign-in attempted.",
        ),
        Fault::AuthRefused => lane.text(
            "Провайдер отклонил вход на RD Gateway. Цель не открывалась, NLA не начиналась.",
            "RD Gateway sign-in provider refused authorization. Target was not opened and NLA did not start.",
        ),
        Fault::GatewayStep(stage @ ("OUTSTARTRESET" | "INSTARTRESET"), _, _) => lane.text(
            &format!("Соединение сброшено при первом HTTP-запросе [GW:{stage}]."),
            &format!("Connection reset during the initial HTTP request [GW:{stage}]."),
        ),
        Fault::GatewayStep(stage @ ("OUTAUTHRESET" | "INAUTHRESET"), _, _) => lane.text(
            &format!("Соединение сброшено во время входа на шлюз [GW:{stage}]."),
            &format!("Connection reset during gateway sign-in [GW:{stage}]."),
        ),
        Fault::GatewayStep("OUTSEED", _, _) => lane.text(
            "Не получено начало потока OUT. Канал IN не открывался [GW:OUTSEED].",
            "Missing OUT stream preamble. The IN channel was not opened [GW:OUTSEED].",
        ),
        Fault::GatewayStep(stage, "policy", code) => {
            let value = code.map(|n| format!(" 0x{n:08X}")).unwrap_or_default();
            lane.text(
                &format!("Клиент не может обеспечить условия туннеля RD Gateway [GW:{stage}]{value}. Сеанс RDP не запущен."),
                &format!("Cannot enforce RD Gateway tunnel policy [GW:{stage}]{value}. RDP session not started."),
            )
        }
        Fault::GatewayStep(stage, category, code) => {
            let status = match code {
                Some(n) if category == "HTTP" => format!(" HTTP {n}"),
                Some(n) => format!(" 0x{n:08X}"),
                None => String::new(),
            };
            lane.text(
                &format!("Канал RD Gateway прерван [GW:{stage}]{status} ({category})."),
                &format!("RD Gateway channel interrupted [GW:{stage}]{status} ({category})."),
            )
        }
        Fault::Channel(stage) => lane.text(
            &format!("Канал RD Gateway прерван на этапе {stage}."),
            &format!("RD Gateway channel interrupted at {stage}."),
        ),
        Fault::Inspect(InspectFault::Channel(stage)) => lane.text(
            &format!("Канал RD Gateway прерван во время проверки цели ({stage}). NLA не начиналась."),
            &format!("RD Gateway channel interrupted while checking target ({stage}). NLA did not start."),
        ),
        Fault::Inspect(InspectFault::TargetRefused(code)) => lane.text(
            &format!("Целевой узел отклонил согласование RDP (код {code}). Канал закрыт до входа на цель."),
            &format!("Target refused RDP negotiation (code {code}). Channel closed before target sign-in."),
        ),
        Fault::Inspect(InspectFault::TargetMode) => lane.text(
            "Целевой узел не выбрал требуемый режим RDP (HYBRID). Вход на цель не выполнялся.",
            "Target did not select the required RDP mode (HYBRID). No target sign-in attempted.",
        ),
        Fault::Inspect(InspectFault::Target(reason)) => lane.text(
            &format!("Проверка цели не пройдена ({reason}). Канал RD Gateway закрыт, NLA не начиналась."),
            &format!("Target check failed ({reason}). RD Gateway channel closed and NLA did not start."),
        ),
        Fault::TargetDenied => lane.text(
            "Доверие к сертификату цели отклонено. Канал RD Gateway закрыт, NLA не начиналась.",
            "Target certificate declined. RD Gateway channel closed and NLA did not start.",
        ),
        Fault::RouteChanged => lane.text(
            "Маршрут RD Gateway изменён. Требуется новое явное согласие.",
            "RD Gateway route changed. A new explicit consent is required.",
        ),
        Fault::TrustChanged => lane.text(
            "Доверие к RDP изменилось. Подключение остановлено.",
            "RDP trust changed. Connection stopped.",
        ),
        Fault::Inspect(InspectFault::Certificate(peer::CertIssue::Name)) => lane.text(
            "Имя цели не соответствует сертификату RDP. Вход на цель не выполнялся.",
            "Target name does not match the RDP certificate. No target sign-in attempted.",
        ),
        Fault::Inspect(InspectFault::Certificate(peer::CertIssue::Expired | peer::CertIssue::NotYetValid)) => lane.text(
            "Сертификат RDP-цели недействителен на текущую дату. Вход на цель не выполнялся.",
            "The target RDP certificate is not valid at this time. No target sign-in attempted.",
        ),
        Fault::Inspect(InspectFault::Certificate(peer::CertIssue::Other)) => lane.text(
            "Не удалось проверить сертификат RDP-цели. Вход на цель не выполнялся.",
            "Could not verify the target RDP certificate. No target sign-in attempted.",
        ),
        Fault::Inspect(InspectFault::Certificate(peer::CertIssue::Changed)) | Fault::CertificateChanged => lane.text(
            "Сертификат RDP-цели изменился. Канал RD Gateway закрыт до входа.",
            "Target RDP certificate changed. RD Gateway channel closed before sign-in.",
        ),
        Fault::Timeout => lane.text(
            "Время ожидания этапа RD Gateway истекло.",
            "RD Gateway stage timed out.",
        ),
        Fault::InvalidRoute => lane.text(
            "Некорректный маршрут RD Gateway. Прямое подключение не выполняется.",
            "Invalid RD Gateway route. Direct connection is not attempted.",
        ),
        Fault::Worker => lane.text(
            "Операция RD Gateway прервана.",
            "RD Gateway operation interrupted.",
        ),
    };
    lane.text(
        &format!("RD Gateway: {detail} Без повтора и прямого подключения."),
        &format!("RD Gateway: {detail} No retry or direct fallback."),
    )
}

pub(super) fn interrupted(lane: &Lane, stage: &str, error: anyhow::Error) -> anyhow::Error {
    if stopped(lane) {
        return Fault::Cancelled.into_error(lane);
    }
    anyhow!(
        "{}",
        lane.text(
            &format!("RD Gateway · {stage}: {error}"),
            &format!("RD Gateway · {stage}: {error}")
        )
    )
}
