# MCPでプレート・材料・印刷キューを操作する

Streamable HTTP対応のMCPクライアントから、プレートの保存・更新、製品と色、共通温度、AMSの対応と使用順、印刷キューへの追加・継続を操作できます。
ブラウザと同じAPI・SQLiteを使います。順序変更や待機ジョブの削除は画面から行います。

## 接続

起動済みOrcaServerの`http://127.0.0.1:3000/mcp`を、クライアントのStreamable HTTP接続先に設定します。
別端末から使う場合はホスト名・ポートをサーバーのものに置き換えます。接続範囲は信頼できるLAN/Tailscaleに制限してください。
追加のMCPプロセスやトークン設定は不要です。ブラウザからの別originの書込みは拒否します。

SCAD参照の作成・更新には、サーバーの[SCAD_LIVE_URL](container.md#起動と接続)を設定します。
材料の機種別設定・工程候補には同梱OrcaSlicerが必要です。公式コンテナには含まれます。

クライアントで接続し、`tools/list`を取得します。各toolの`inputSchema`が引数のJSON Schemaです。
通常のクライアントは接続時の初期化とtool一覧取得を行います。
本書のJSON例は`tools/call`の`arguments`に渡す値です。

成功時の`structuredContent`は`{"data":...}`です。プレートの保存・取得は`ui_path`も返し、
接続したサーバーのブラウザURLに付けると詳細画面を開けます。`content`にも同じJSONを返します。

## モデル10個をプレートに保存する

まず`scad_models`で公開済みSTLを検索します。

```json
{"q":"gridfinity"}
```

返された相対パスを使って`plate_save`を呼びます。次の`Gridfinity/bin.stl`は実際の検索結果に置き換えてください。

```json
{
  "plate": {
    "name": "Gridfinity bins ×10",
    "models": [
      {"name":"Gridfinity/bin.stl","source":"Gridfinity/bin.stl","quantity":10}
    ],
    "conditions": {
      "filament_id":null
    }
  }
}
```

保存結果の`data`には`id`、`version`、`name`、`models`、`conditions`が入ります。
`ui_path`は`/plates/保存されたID`です。モデルの個数合計は1〜64個です。
保存時はscad-liveの一覧で存在を確認し、STL本体はキュー追加後の試算と印刷準備時に取得します。SCAD自体の公開はscad-live側で行ってください。

更新する場合は`plate_get`に`{"id":"取得したプレートID"}`を渡し、現在の構成・版を読みます。
`plate_save`の外側に同じ`id`を指定し、`plate.version`と保存する全モデル・全条件を送ります。
既存モデルの`id`を保持してください。アップロード済みSTLはそのプレート内のモデルIDと`source:null`で保持できます。
MCPからファイル本体をアップロードする操作はありません。

`plate.conditions`は材料（`filament_id`・`secondary_filament_id`・`support_interface_filament_id`）、`sparse_infill_pattern`・`sparse_infill_density`・`wall_loops`、`brim_enabled`・`support_enabled`、`start_options`です。
機種・ノズル、工程、ビルドプレートはプリンターが持ちます。`required_machine_profile_key`・`process_profile_key`・`bed_type`を送ると、黙って無視せず入力エラーになります。
主材料・インフィル・充填率・壁の枚数は、新規作成の省略・`null`にサーバーが[保存済みの初期値とAMS材料](plates.md#新規作成の初期値)を適用します。明示した有効値を優先します。
保存応答の`conditions`を確認してください。所要時間は`plate_slice_get`がプリンターごとに返します。
更新ではこれらの省略・`null`が解除となるため、保持する条件も送ります。
ブリム・サポートの有無は省略時OFF、`null`は不可です。[サポート接触面の材料](plates.md#サポートを使う)も`conditions`で指定できます。
保存成功と印刷可能は別です。`plate_admission`で、選んだ実機に追加できるかと理由を確認できます。

## 製品に色と共通温度を追加する

`filament_products`で既存製品と色・設定を読み、対象の製品IDを選びます。
`filament_color_save`なら、共通温度を入力し直さずに黄色を追加できます。

```json
{"product_id":"取得した製品ID","data":{"name":"Yellow","color":"FFFF00FF"}}
```

返された色の`data.id`を、プレートやAMSの`filament_id`に使います。製品IDとは異なります。
色の更新は同じ引数に色の`id`を追加します。色名から別のRGBAへ置き換えず、正確な8桁の値を保持します。

温度は`filament_profiles`で機種に対応する基本プロファイルを調べ、`filament_setting_save`で製品へ保存します。
既存設定の更新には製品詳細から取得した設定IDを外側の`id`へ指定します。

```json
{
  "product_id":"取得した製品ID",
  "id":"取得した設定ID",
  "data": {
    "machine_profile_key":"取得した機種・ノズルキー",
    "base_profile_key":"互換候補から選んだキー",
    "overrides_json":{"nozzle_temperature":218}
  }
}
```

未指定の温度差分は基本値に戻り、その製品の全色へ反映します。
値の範囲、AMSの観測と台帳の違いは[材料管理](filaments.md)を参照してください。

## 保存したプレートをキューへ追加する

`plate_save`はプレートの保存だけを行い、キューへの追加や印刷開始は行いません。
対象の実機が未確定なら`printers`の実機IDから選びます。同じ機種名だけで複数台を区別しないでください。

まず`plate_admission`へ`{"printer_id":"対象の実機ID","plate_id":"プレートID"}`を渡し、`allowed`がtrueであることと現在の`plate_version`を確認します。
追加できない場合は`reason`を確認し、材料設定・AMS装填・モデル構成などを見直してください。
次に`queue_get`へ`{"printer_id":"対象の実機ID"}`を渡し、`epoch`・`generation`・`request_id`を取得して`queue_add`を呼びます。

```json
{
  "printer_id": "対象の実機ID",
  "epoch": "取得したepoch",
  "generation": 0,
  "request_id": "取得したrequest_id",
  "plate_id": "プレートID",
  "plate_version": 1
}
```

成功時は`data`に更新後のキューが返り、`waiting`の末尾に追加したジョブ（`id`を含む）が入ります。
受け入れ不可（材料未設定・機種別設定なし・台に乗らない・未装填・未同期など）や古い`plate_version`・`epoch`・`generation`は理由付きで拒否され、キューは変わりません。
`queue_add`は待機末尾への追加だけを行い、印刷の開始や転送は行いません。印刷を始めるには空のビルドプレートを確認したうえで下の`queue_continue`を呼びます。

結果が分からない場合は保存した引数をそのまま再送でき、同じ`request_id`で二重追加を防ぎます。
409では`plate_admission`と`queue_get`を読み直して変化や理由を確認してください。

## 取り外したあとに次へ進む

対象のプリンターが決まった会話では、「取り外したので次へ」の一度の指示で継続できます。
空のビルドプレートを戻したという申告を受けたクライアントは、同じ確認を聞き直す必要はありません。
対象が未確定なら`printers`の実機IDから選びます。同じ機種名だけで複数台を区別しないでください。

`queue_get`へ`{"printer_id":"対象の実機ID"}`を渡します。
通常の継続では`current`が`awaiting_removal`で、`allowed.next`がtrueの先頭を使います。
次の例の値をその応答で置き換え、`queue_continue`を呼びます。

```json
{
  "printer_id": "対象の実機ID",
  "epoch": "取得したepoch",
  "generation": 1,
  "request_id": "取得したrequest_id",
  "next_job": "waiting[0].id",
  "removed_job": "current.id"
}
```

最初の開始では`removed_job:null`です。待機がなければ`next_job:null`と`current.id`を送り、
`allowed.discard`の範囲で取り外しを完了します。この操作では印刷を開始しません。両方なければ操作は不要です。
2つの項目は省略できず、対象がない側へ明示的に`null`を送ります。成功時は`data`に更新後のキューを返します。

先頭が保留なら`hold_reason`を伝え、後続へ飛ばしません。`needs_attention`の再印刷には以下の`queue_retry`を使います。
FINISH、再起動、画面表示だけでは次の印刷を始めません。結果不明時は保存した引数をそのまま再送できます。
409では状態を読み直して対象の変化を伝え、別ジョブへ自動で差し替えません。

## 停止したジョブを最初から再印刷する

対象の再印刷指示と、造形物を取り外して空のプレートを戻したという申告を受けたら、`queue_get`で状態を取得します。
同じ確認を聞き直す必要はありません。`current.state`が`needs_attention`で`allowed.retry`がtrueなら、
取得した値を次の引数へ入れて`queue_retry`を呼びます。

```json
{
  "printer_id": "対象の実機ID",
  "epoch": "取得したepoch",
  "generation": 1,
  "request_id": "取得したrequest_id",
  "expected_job": "current.id"
}
```

前の試行のモデル・印刷条件を使い、新しい試行として最初から準備・転送します。
成功応答は準備の受理です。印刷開始は`queue_get`の`current.state: printing`で確認してください。
`allowed.retry`がfalseなら`recovery.retry_reason`を伝え、本体や材料の状態を確認します。
停止報告・画面表示だけで実行せず、通常継続の`queue_continue`で代用しません。
結果が不明なら同じ引数を再送します。409では状態を読み直し、変わった対象へ自動で差し替えません。

## Toolと引数

`id`は各読取り・保存結果から取得します。「任意」は省略可能で、それ以外は必須です。
`data`内の型・未許可キーも検証します。

| Tool | 引数と内容 |
| --- | --- |
| `scad_models` | 任意の`q: string`。公開済みモデルの部分列検索。 |
| `plate_list` | 任意の`q: string`。保存済みプレートの検索。アーカイブ済みは含みません。 |
| `plate_get` | `id: string`。詳細・版・管理画面パス。 |
| `plate_save` | 任意の`id: string`と`plate`。新規はID省略、更新は現在版を含む全構成。形式は[プレートAPI](plates.md)。 |
| `plate_slice_get` | `id: string`。`printers`にプリンターごとの状態・秒数・理由（`unfit`は台に乗らない、`material_setting`はその機種の材料設定なし）。[形式](plates.md#プリンターごとの試算)。 |
| `plate_slice_retry` | `id: string`。全プリンターの試算をやり直します。キュー追加・印刷は行いません。 |
| `filament_products` | 引数なし。製品・色・共通設定一覧。 |
| `filament_product` | `id: string`。製品詳細と解決済み温度。 |
| `filament_product_save` | 任意の`id`と`data: {name,vendor,material,bambu_filament_id}`。最後の項目は文字列またはnull。 |
| `filament_color_save` | `product_id`、任意の色`id`、`data: {name,color}`。RGBA色の追加・更新。 |
| `filament_setting_save` | `product_id`、任意の設定`id`、`data: {machine_profile_key,base_profile_key,overrides_json}`。共通設定の追加・更新。 |
| `filament_profiles` | `product_id`、`machine`。材料と機種に対応する基本プロファイル。 |
| `filaments_search` | 任意の`q`。製品・メーカー・材料・色から色IDを検索。 |
| `printers` | 引数なし。登録実機と報告状態。 |
| `ams_get` | `printer_id`。slot ID・revision・観測・材料対応・使用順。 |
| `ams_assign` | `printer_id`、`slot_id`、`revision: integer`、`filament_id: string or null`。色IDの割当/解除。最後の項目は省略不可。 |
| `ams_resolve` | `printer_id`、`filament_id`。現在使用できる候補と開始時の優先slot。 |
| `ams_prioritize` | `printer_id`、`priority: {filament_id,order:[{id,revision}]}`。現在の同一材料グループ全件を使用順に指定。 |
| `plate_options` | 任意の`machine`。所持機の機種/ノズル一覧と、指定機種の工程・材料・bed候補。プリンターの設定と材料の機種別設定に使います。 |
| `plate_admission` | `printer_id`、`plate_id`。現在版の`plate_version`、実機が今使う給材元`feed`、`allowed`、`reason`。 |
| `queue_get` | `printer_id`。現在ジョブ・待機先頭・可否・復旧できない理由・要求に使う識別値。 |
| `queue_add` | `printer_id`、`epoch`、`generation: integer`、`request_id`、`plate_id`、`plate_version: integer`。保存済みプレートを待機末尾へ追加。印刷は開始しません。 |
| `queue_continue` | `printer_id`、`epoch`、`generation: integer`、`request_id`、`next_job: string or null`、`removed_job: string or null`。開始・継続または最後の取り外し完了。 |
| `printer_control` | `printer_id`、`control`（[本体の操作API](printer.md#本体の操作api)の`action`と項目）。一時停止・停止・温度・照明・ロードなど。利用者が対象機へ明示的に指示した場合だけ使います。 |
| `queue_retry` | `printer_id`、`epoch`、`generation: integer`、`request_id`、`expected_job: string`。要確認ジョブを固定済み条件から新しい試行で再印刷。 |

`plate_admission`は、材料の不足、その機種の材料設定の不足、台に乗らないこと、未同期や該当材料の未装填など、通常のキュー追加と同じ判断を返します。
`printer_id`は実物を識別します。同型機が複数あるときも対象を区別してください。
AMSの使用順は印刷開始時の順序です。機器の自動補充順や現在の印刷を変更する操作ではありません。

## エラーと結果不明時

tool実行時の拒否は`isError:true`と`structuredContent`の`status`・`error`に返します。
例えば古いプレート版は次の結果になります。

```json
{"status":409,"error":"Plate changed; reload before saving"}
```

400は不正な値・未知のモデル参照、404は存在しないID、409は古い版・revisionや現在状態との競合です。
JSON Schemaに合わない型や未許可の引数は、MCPの引数エラーまたはAPIの422です。
SCAD未設定などは503、上流の通信・応答異常は502です。
拒否された保存で既存の正常な構成やAMSの対応を部分更新しません。

通信断などで結果が分からない場合は、作成をそのまま再送しないでください。
`plate_list/get`や`filament_products/product`で名前・構成・色・設定を読み、保存されたか確認します。
AMSの操作も`ams_get/resolve`で読み直します。既存設定の更新は全置換なので、必要な値を保持して送ってください。

配布イメージと対応ソースは[リリース一覧](https://github.com/miyabi-sunny-side/orca-server/releases)から取得できます。
MCPの導入だけで保存形式は変わりません。データ更新と復旧の手順は[コンテナガイド](container.md)を参照してください。
