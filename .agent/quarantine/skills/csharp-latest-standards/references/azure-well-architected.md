# .NET Microservice Reliability & Architecture Pillars

> **Nguồn**: [Microsoft Azure Architecture Center](https://learn.microsoft.com/azure/architecture/)

## Core Pillars for Cogain Architecture
1. **Reliability**: Retry policy có kiểm soát (chú ý buffer khi EF bật `EnableRetryOnFailure`), `CompensationScope` cho giao dịch phân tán.
2. **Security**: Không lưu secret trong mã nguồn hoặc log; kiểm soát RBAC `Resource.Action` và `X-Employee-Id`.
3. **Performance Efficiency**: Redis caching kèm invalidation rõ ràng, `AsNoTracking()`, batch gRPC lookup.
4. **Operational Excellence**: Structured logging qua Serilog, không nuốt lỗi trong `catch {}`.
