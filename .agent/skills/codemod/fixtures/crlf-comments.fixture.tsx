import { CustomTable } from '@shared/components/custom-table';

export function CrlfCommentsPage({ query }: { query: any }) {
  // Dòng mẫu CRLF với Unicode Tiếng Việt
  return <CustomTable data={[]} columns={[]} loading={query.isFetching} />;
}
