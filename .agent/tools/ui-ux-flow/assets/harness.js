// Fixture trang đo: dựng primitive @shared/ui THẬT qua /@fs của Vite dev server bizdoc.
// Chép nguyên từ lab/primitive-probe.cjs để số đo so khớp được; chỉ là dữ liệu dựng trang, không có logic đo.
// __SHARED__ được thay bằng '/@fs/<repo>/frontend/shared/' lúc chạy.
const S='__SHARED__';
const btnSrc = await (await fetch(S+'ui/button.tsx')).text();
const v = btnSrc.match(/\/node_modules\/\.vite\/deps\/react\.js\?v=([a-z0-9]+)/)[1];
const dep = (n) => '/node_modules/.vite/deps/' + n + '.js?v=' + v;
await import('/src/index.css');
await import('/src/i18n/index.ts');
const Rm = await import(dep('react')); const React = Rm.default || Rm;
const RDm = await import(dep('react-dom_client')); const RD = RDm.default || RDm;
const sonner = await import(dep('sonner'));
const h = React.createElement;
const [B, C, Sw, RG, Lb, In, DM, Dg, Tt, Pp, Tb, Sl, Cb, AD, Son] = await Promise.all([
  'button','checkbox','switch','radio-group','label','input','dropdown-menu','dialog','tooltip','popover','tabs','select','combobox','alert-dialog','sonner'
].map(n => import(S+'ui/'+n+'.tsx')));
const opts = Array.from({length: 60}, (_, i) => ({ value: 'v'+i, label: 'Nhân viên số ' + i + ' - Phòng Kế toán tổng hợp', code: 'NV' + String(i).padStart(4,'0') }));
function App() {
  const [cb, setCb] = React.useState(undefined);
  return h(Tt.TooltipProvider, null,
    h('div', { style: { padding: 24, display: 'flex', flexDirection: 'column', gap: 16, maxWidth: 900 } },
      h('div', { style: { display: 'flex', gap: 8, alignItems: 'center' } },
        h(B.Button, { 'data-t': 'btn-default' }, 'Lưu'),
        h(B.Button, { 'data-t': 'btn-sm-outline', size: 'sm', variant: 'outline' }, 'Hủy'),
        h(B.Button, { 'data-t': 'btn-icon', size: 'icon', 'aria-label': 'Sửa' }, '✎'),
        h(B.Button, { 'data-t': 'btn-icon-sm', size: 'icon-sm', variant: 'ghost', 'aria-label': 'Xóa' }, '×'),
        h(B.Button, { 'data-t': 'btn-tooltip', size: 'icon-sm', variant: 'ghost', tooltip: 'Xem chi tiết', 'aria-label': 'Xem' }, '👁'),
        h(B.Button, { 'data-t': 'btn-toast', size: 'sm', onClick: () => sonner.toast.success('Đã lưu phiếu') }, 'Toast'),
      ),
      h('div', { style: { display: 'flex', gap: 16, alignItems: 'center' } },
        h('div', { className: 'flex items-center gap-2' }, h(C.Checkbox, { id: 'cb1', 'data-t': 'checkbox' }), h(Lb.Label, { htmlFor: 'cb1', 'data-t': 'checkbox-label' }, 'Đã duyệt')),
        h('div', { className: 'flex items-center gap-2' }, h(Sw.Switch, { id: 'sw1', 'data-t': 'switch' }), h(Lb.Label, { htmlFor: 'sw1', 'data-t': 'switch-label' }, 'Kích hoạt')),
        h(RG.RadioGroup, { defaultValue: 'a', className: 'flex gap-3', 'data-t': 'radiogroup' },
          h('div', { className: 'flex items-center gap-2' }, h(RG.RadioGroupItem, { value: 'a', id: 'r1', 'data-t': 'radio' }), h(Lb.Label, { htmlFor: 'r1' }, 'Ca ngày')),
          h('div', { className: 'flex items-center gap-2' }, h(RG.RadioGroupItem, { value: 'b', id: 'r2' }), h(Lb.Label, { htmlFor: 'r2' }, 'Ca đêm')),
        ),
      ),
      h('div', { style: { display: 'flex', gap: 8, alignItems: 'center' } },
        h(In.Input, { 'data-t': 'input', placeholder: 'Nhập mã phiếu', 'aria-label': 'Mã phiếu' }),
        h(Sl.Select, null, h(Sl.SelectTrigger, { 'data-t': 'select-trigger', className: 'w-56' }, h(Sl.SelectValue, { placeholder: 'Chọn trạng thái' })),
          h(Sl.SelectContent, null, ['Nháp','Chờ duyệt','Đã duyệt','Từ chối','Đã hủy'].map((x, i) => h(Sl.SelectItem, { key: x, value: 's'+i }, x)))),
        h('div', { className: 'w-72', 'data-t': 'combobox-wrap' }, h(Cb.Combobox, { options: opts, value: cb, onValueChange: setCb, placeholder: 'Chọn nhân viên', clearable: true, showCode: true })),
      ),
      h('div', { style: { display: 'flex', gap: 8 } },
        h(DM.DropdownMenu, null,
          h(DM.DropdownMenuTrigger, { asChild: true }, h(B.Button, { 'data-t': 'menu-trigger', variant: 'outline', size: 'sm' }, 'Thao tác')),
          h(DM.DropdownMenuContent, null,
            h(DM.DropdownMenuItem, null, 'Sao chép'), h(DM.DropdownMenuItem, null, 'In phiếu'),
            h(DM.DropdownMenuSub, null, h(DM.DropdownMenuSubTrigger, null, 'Xuất'), h(DM.DropdownMenuSubContent, null, h(DM.DropdownMenuItem, null, 'Excel'), h(DM.DropdownMenuItem, null, 'PDF'))),
            h(DM.DropdownMenuItem, { variant: 'destructive' }, 'Xóa'))),
        h(Dg.Dialog, null,
          h(Dg.DialogTrigger, { asChild: true }, h(B.Button, { 'data-t': 'dialog-trigger', size: 'sm' }, 'Mở dialog')),
          h(Dg.DialogContent, null,
            h(Dg.DialogHeader, null, h(Dg.DialogTitle, null, 'Tạo phiếu'), h(Dg.DialogDescription, null, 'Nhập thông tin phiếu')),
            h(In.Input, { 'aria-label': 'Tên phiếu', 'data-t': 'dialog-input' }),
            h(Dg.DialogFooter, null, h(Dg.DialogClose, { asChild: true }, h(B.Button, { variant: 'outline' }, 'Hủy')), h(B.Button, null, 'Lưu')))),
        h(Pp.Popover, null, h(Pp.PopoverTrigger, { asChild: true }, h(B.Button, { 'data-t': 'popover-trigger', size: 'sm', variant: 'outline' }, 'Bộ lọc')), h(Pp.PopoverContent, null, h('p', null, 'Nội dung lọc'))),
        h(AD.AlertDialog, null, h(AD.AlertDialogTrigger, { asChild: true }, h(B.Button, { 'data-t': 'alert-trigger', size: 'sm', variant: 'destructive' }, 'Xóa')),
          h(AD.AlertDialogContent, null, h(AD.AlertDialogHeader, null, h(AD.AlertDialogTitle, null, 'Xóa phiếu?'), h(AD.AlertDialogDescription, null, 'Không thể hoàn tác.')),
            h(AD.AlertDialogFooter, null, h(AD.AlertDialogCancel, null, 'Hủy'), h(AD.AlertDialogAction, null, 'Xóa')))),
      ),
      h(Tb.Tabs, { defaultValue: 't1' }, h(Tb.TabsList, null, h(Tb.TabsTrigger, { value: 't1', 'data-t': 'tab1' }, 'Thông tin'), h(Tb.TabsTrigger, { value: 't2' }, 'Chi tiết'), h(Tb.TabsTrigger, { value: 't3' }, 'Lịch sử')),
        h(Tb.TabsContent, { value: 't1' }, h('p', { className: 'text-muted-foreground text-sm' }, 'Mô tả phụ muted-foreground')), h(Tb.TabsContent, { value: 't2' }, 'B'), h(Tb.TabsContent, { value: 't3' }, 'C')),
    ),
    h(Son.Toaster, null));
}
RD.createRoot(document.getElementById('root')).render(h(App));
window.__ready = true;
