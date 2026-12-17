/** Host bridge contract supplied to `ui/widgets/store/` feature modules. */
export interface StoreHostAdapter {
  state: ImpApi['state'];
  el: ImpApi['el'];
  api: ImpApi['api'];
  emit: ImpApi['emit'];
  toast: ImpApi['toast'];
  relTime: ImpApi['relTime'];
  uploadBlob: NonNullable<ImpApi['uploadBlob']>;
  fmtNumber: (value: unknown, opts?: Intl.NumberFormatOptions) => string;
  rerender: () => void;
  registerWidget: (desc: WidgetDescriptor) => void;
  registerDecorator: (dec: WidgetDecorator) => void;
  slackMarkdown?: () => Window['IMP_SLACK_MD'] | null;
}
