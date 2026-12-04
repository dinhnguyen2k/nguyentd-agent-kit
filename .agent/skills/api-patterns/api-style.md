# Chọn giao thức API trong Cogain

Tài liệu tham chiếu chọn đúng chuẩn giao tiếp giữa các tầng trong hệ sinh thái .NET 8 + React 19 của Cogain.

## Cây quyết định

```text
Ai đang gọi API?
│
├── Frontend (React apps / TanStack Query) <-> Microservice API
│   └── REST JSON chuẩn hóa qua BaseController + Result<T> / PagedResult<T>
│
├── Microservice A <-> Microservice B (truy vấn/lệnh đồng bộ cần phản hồi ngay)
│   └── gRPC + GrpcLookupFetchHelpers.FetchResultAsync (hợp đồng `.proto` trong BuildingBlocks)
│
└── Microservice A -> các service khác (sự kiện/đồng bộ bất đồng bộ hoặc bù trừ)
    └── MassTransit Event Bus + Outbox/Saga
```

## So sánh nhanh

| Tiêu chí | REST (`Result<T>`) | gRPC (`.proto`) | MassTransit Event |
| --- | --- | --- | --- |
| **Dùng cho** | Frontend <-> API | Service <-> Service (đồng bộ) | Service -> Service (bất đồng bộ) |
| **Hợp đồng** | DTO C# + TypeScript (`@shared/types`) | Protobuf trong `BuildingBlocks` | Integration Event trong `BuildingBlocks` |
| **Lỗi nghiệp vụ** | HTTP `400` (`Result.Failure(msg)`) | `IGrpcStatusResponse` (`Success`, `Message`) | Retry / Dead-letter / Compensation |
