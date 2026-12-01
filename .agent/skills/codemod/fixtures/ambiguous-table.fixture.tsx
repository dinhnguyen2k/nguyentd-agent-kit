import { CustomTable } from '@shared/components/custom-table';

export function AmbiguousPage({ q1, q2, extra }: { q1: any; q2: any; extra: Record<string, unknown> }) {
  return (
    <>
      <CustomTable data={[]} columns={[]} loading={q1.isFetching || q2.isFetching} />
      <CustomTable data={[]} columns={[]} loading={q1.isFetching} fetching={q1.isFetching} />
      <CustomTable data={[]} columns={[]} loading={q1.isFetching} {...extra} />
      <CustomTable data={[]} columns={[]} loading={/* giữ nguyên */ q1.isFetching} />
    </>
  );
}
