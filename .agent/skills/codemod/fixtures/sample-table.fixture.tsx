import { CustomTable } from '@shared/components/custom-table';
import { ReportDetailTable } from '@shared/components/report-detail-table';

export function SamplePage({ listQuery, reportQuery }: { listQuery: any; reportQuery: any }) {
  // Giữ nguyên comment Tiếng Việt và định dạng
  return (
    <div>
      <CustomTable data={[]} columns={[]} loading={listQuery.isFetching} />
      <ReportDetailTable data={[]} columns={[]} loading={reportQuery.dataQuery.isFetching} />
    </div>
  );
}
