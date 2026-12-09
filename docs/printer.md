# プリンターの登録・接続・印刷

P1SへMQTT/TLSで接続し、印刷状態・進捗・エラー番号・AMSトレイ情報を取得します。
印刷準備で生成した3MFをFTPSで転送し、指定したAMSトレイから印刷を開始できます。
同梱OrcaSlicerのBBLプロファイルから、単一ノズル構成を選べます。
通信は既存のBambu LAN経路、印刷は単一材料・AMSからの供給です。P1S以外の通信・実印刷は未確認です。
クラウド認証や自動発見は行いません。
印刷の開始と復旧には[キューAPI](queue.md)を使います。

## 画面から登録する

メニューの「プリンター」で一覧を開き、「追加」を選びます。
名前、機種・装着ノズル径、材質、既定の工程、プレート種類を入力します。
接続情報はIPアドレス、シリアル、LANアクセスコード、TLS証明書のPEM本文です。
保存後は接続状態を機器ごとに表示します。未接続でも編集・削除できます。

機種と径はOrcaのmachine profileで識別します。工程・材料の候補はその構成に対応するものだけです。
ノズル材質はステンレス・焼入れ鋼・未確認から選びます。登録は物理センサーによる装着確認ではありません。
交換後は本体の設定も合わせてください。本体が申告する径・材質を受信できた場合は、印刷前にも照合します。

機器名または「設定を編集」から変更します。アクセスコード・証明書は表示せず、空欄なら既存値を維持します。
準備中・印刷中・取り外し待ち・要確認でも、名前・既定の工程・プレート種類は変更できます。
工程とプレート種類はこのプリンターの試算と次の印刷準備に使います。変更してもそのプリンターの試算だけを再計算し、機器へ再接続せず、進行中の印刷の固定入力は維持します。
待機ジョブだけなら接続先・ノズルを変更できます。待機ジョブは変更後の機種で解決し、材料設定がない等で刷れなければ保留となります。
機器を削除するには、先に全ジョブを終了・取消してください。

一覧では、[新規プレートの初期値](plates.md#新規作成の初期値)に使う機器も選べます。1台だけなら自動で選択します。

## SQLiteと初回取り込み

`<PLATES_DIR>/orca.sqlite3`の`printers`テーブルへ設定を保存します。schemaは
SQLiteの`PRAGMA user_version`で管理します。初期化と環境変数からの取り込みは同じtransactionで確定します。
失敗すれば未完了の初期化を取り消します。新しいschemaを古い実行ファイルで開く場合は、書き換えずに起動を拒否します。

DB初期化時だけ、下記の`P1_*`を1台分として取り込みます。この機器のIDは`p1`です。
設定がなければ空の台帳を作ります。その後の再起動では環境変数を読み直さず、UI/APIの変更や削除を維持します。
空の台帳を初期化した後に`P1_*`を追加しても取り込みません。その場合は画面から登録してください。

DBにはアクセスコードと証明書の本文も保存するため、作成時のファイル権限は所有者のみ読書きできる0600です。
バックアップも非公開で保管します。停止したサーバーの保存ボリューム全体を取得してください。
旧版へ戻す場合は、その版の保存領域とイメージを組にして復元します。新しいDBのversionだけを書き換えないでください。
プレート構成とキューも同じDBへ保存します。[更新とバックアップ](container.md#更新とバックアップ)に旧ファイル形式の移行条件をまとめています。

### 台帳API

| メソッドとパス | 操作 |
| --- | --- |
| `GET /api/printers` | 設定・接続状態の一覧。 |
| `POST /api/printers` | 設定をJSONで追加。201と生成したIDを返します。 |
| `GET /api/printers/{id}` | 指定機器の設定・接続状態。 |
| `PUT /api/printers/{id}` | 設定をJSONで更新。IDは変わりません。 |
| `DELETE /api/printers/{id}` | 未使用の機器を削除。成功は204。 |
| `GET /api/printers/profiles` | 使用可能なmachine profileのkey・機種・ノズル径。 |

POST/PUTには名前と接続先として`name`、`host`（IPアドレス）、`serial`が必要です。
構成は`machine_profile_key`、`default_process_profile_key`、`bed_type`、`nozzle_material`で指定します。
材質は`stainless_steel`、`hardened_steel`、`unknown`です。
POSTでは`access_code`と`tls_certificate`（PEM本文）も必要です。PUTでは省略・空文字で保持します。
`mqtt_port`、`ftps_port`、`start_timeout_secs`の既定値は8883、990、600です。

応答は秘密値を含めず、`status`に接続・印刷状態、`machine`にプロファイル由来の機種・径を返します。
保存したプロファイルが消失した場合は`configuration_error`を表示し、その機器の操作を拒否します。
機器の一覧・修正・削除は利用できます。未知のprofileをP1Sへ置き換えることはありません。
Orcaを導入しない監視専用の旧構成では、既存P1S 0.4mm・標準工程だけを利用できます。

## 接続設定

サーバーから到達できるP1SのIPアドレス、シリアル番号、LANアクセスコードを用意します。
端末側のLAN接続を許可する設定は、利用中のファームウェアの案内に従ってください。

| 環境変数 | 内容 |
| --- | --- |
| `P1_IP` | プリンターのIPv4またはIPv6アドレス。 |
| `P1_SERIAL` | シリアル番号。MQTT topicの識別に使用します。 |
| `P1_ACCESS_CODE` | LANアクセスコード。サーバー側だけで使用します。 |
| `P1_TLS_CERT` | 接続を許可するプリンター証明書1枚を持つPEMファイル。 |
| `P1_MQTT_PORT` | 既定8883。変更する場合は1〜65535の整数。 |
| `P1_FTPS_PORT` | 既定990。implicit FTPSの制御ポート。データ接続はPASVで通知されたポートを使います。 |
| `P1_CAMERA_PORT` | 既定6000。LANカメラ（TLS）のポート。画面の機器設定では「カメラのポート」です。 |
| `P1_START_TIMEOUT_SECS` | 既定600。送信後に印刷開始を確認するまでの上限秒数。1〜3600。 |

上記の環境変数はDB初期化時の取り込み専用です。全て未設定なら空の台帳を作ります。
初期化時に一部だけの指定や不正値、読めない証明書があれば起動しません。既存DBの設定を環境変数で上書きしません。

### プリンター証明書

MQTTとFTPSで同じプリンター証明書を使用する構成に対応します。
指定した証明書と接続先の証明書は、DERのバイト列で照合します。一致しなければ接続しません。
自己署名でも利用できます。
この設定はP1接続専用です。証明書の自動信頼や、アプリ全体のTLS検証の無効化は行いません。
TLS 1.2を使用し、証明書の公開鍵でハンドシェイクの署名を検証します。
CA・ホスト名・有効期限による判定は使いません。証明書が変わった場合は、管理者が接続先を確認してPEMを更新します。

管理するプリンターのIPを`P1_IP`へ指定し、証明書を取得する例です。
取得先が自分のP1Sであることを確認して配置してください。

```sh
openssl s_client -connect "${P1_IP}:8883" -showcerts </dev/null 2>/dev/null | openssl x509 -out printer.pem
openssl x509 -in printer.pem -noout -fingerprint -sha256
```

IPv6の`-connect`引数は`[アドレス]:8883`とします。
秘密鍵は不要です。PEMはサーバーの実行ユーザーから読み取れる場所に置きます。

### サーバーへ渡す

次の値を利用環境に置き換えます。設定ファイルを使う場合はリポジトリ外へ置き、アクセス権を所有者だけに制限します。

```sh
export P1_IP=192.0.2.10
export P1_SERIAL=YOURPRINTERSERIAL
export P1_ACCESS_CODE=YOUR_ACCESS_CODE
export P1_TLS_CERT="$PWD/printer.pem"
cargo run --locked
```

事前の画面ビルドは[開発ガイド](development.md#ソースから起動)を参照してください。
Dockerでは環境変数を`--env-file`で渡し、証明書を読み取り専用でマウントします。
`P1_TLS_CERT`にはコンテナ内のパスを指定してください。実行ユーザーのUID/GIDは10001です。

## 印刷を開始する

プレートをキューへ追加します。機種・ノズル、工程、ビルドプレートは追加先プリンターの設定を使います。[給材元](queue.md#給材元)は実機の報告で決まります。
造形物を除去して空のビルドプレートを戻してから、[キューの開始操作](queue.md#次の印刷と再送)を行います。
開始前と転送後に機器・AMS・材料設定を照合します。残量や物理的な装着状態は利用者も確認してください。

キューの`preparing`は、モデル取得から機器の開始確認までを含みます。
`GET /api/printer/status?printer_id=PRINTER_ID`の`start`で通信段階を確認できます。
AMSでは単一材料のスライサーID 1を、選んだ従来AMSのunit 0〜3・tray 0〜3へ対応づけます。装填未確認のスロットでは開始しません。
外部スプールでは`use_ams: false`、`ams_mapping: [0]`で開始します。[ha-bambulabのLAN印刷](https://github.com/greghesp/ha-bambulab/blob/cd67ed90e08561175a831f35b45773fe427996d7/custom_components/bambu_lab/coordinator.py)と同じ形で、
[BambuStudio](https://github.com/bambulab/BambuStudio/blob/77b9dd94d1e3c432d5e74a18ab8de146ccf3b7c7/src/slic3r/GUI/SelectMachine.cpp)も全材料が外部スプールのとき`use_ams`をfalseにします。
[状態API](#状態api)の`external_spool`は本体が報告した外部スプール（`vt_tray`）の材料・色です。未設定なら`material`は`null`です。

| `start.phase` | 意味 |
| --- | --- |
| `uploading` | FTPS転送中。まだ開始命令を送っていません。 |
| `awaiting_confirmation` | 転送成功後にMQTTへ開始命令を渡し、プリンターの報告を待っています。 |
| `accepted` | 要求番号の一致する受理応答、または同じ印刷名の準備状態を確認しました。 |
| `printing` | 同じ印刷名またはファイル名の`RUNNING`を確認しました。 |
| `paused` | エラーなしの`PAUSE`。同じ印刷が続いており、キューでは`printing`のままです。再開・停止は[本体の操作](#本体の操作api)から行います。 |
| `finished` | 印刷開始を確認した要求について`FINISH`を受信しました。 |
| `upload_failed` / `not_sent` | 転送失敗、本体・AMS状態の変化、転送後に状態を確認できないなどで開始命令を送っていません。 |
| `rejected` | プリンターが要求を拒否しました。 |
| `unknown` | 通信断・タイムアウト・エラーで、開始や終了を確認できていない状態。 |
| `resolved` | 印刷していないと確認できた状態。印刷中から完了報告なしで同じ対象名の待機へ戻った、または再接続後に対象名なしの待機を報告した場合です。 |

機器ごとの進行中ジョブはDB制約で1件に限ります。別プリンターのジョブは独立しています。
試行ID・固定入力・開始前の記録を永続化してから送信します。
転送は最大5分で終了し、データ接続では制御接続のTLSセッションを再利用します。
MQTT命令はretainなしのQoS 0で1回だけ要求し、通信断・タイムアウトで自動再送しません。
確認待ちがタイムアウトした場合は接続を切り、送信待ちのデータを破棄して状態を再取得します。
アップロード済みファイルは、要求ごとに異なる`orca-<UUID>.gcode.3mf`名でSDカードへ残ります。
不要になったものはプリンター側のファイル管理で削除できます。

`unknown`の場合は本体を確認します。印刷中なら新しい要求を出さず、報告の復帰を待ってください。
再起動・通信断・DB復元後も開始命令を自動再送しません。不明状態の解除や再準備は、キューの確認操作で行います。
完了だけで次の印刷を自動実行しません。

## 状態API

```sh
curl --fail http://127.0.0.1:3000/api/printer/status
```

未設定でも200とJSONを返し、`connection`は`unconfigured`、`ready_to_print`は`false`になります。
接続しただけでは同期完了にしません。report topicの購読成功後、request topicへ`pushall`を送信します。
全状態の`push_status`を受信してから差分更新を適用します。retained reportや別端末のtopicは無視します。

| 項目 | 内容 |
| --- | --- |
| `connection` | `unconfigured`、`connecting`、`synchronizing`、`connected`、`disconnected`、`stale`。 |
| `synchronized` | 接続中で全状態を確認し、情報が新しい場合だけ`true`。 |
| `updated_at` | 最後に採用した状態の受信時刻。Unix秒。未取得は`null`。 |
| `ready_to_print` | 同期済み・60秒未満・`IDLE`または`FINISH`・エラー0の場合だけ`true`。 |
| `print` | `state`、`percent`、`remaining_minutes`、`error`、`job_id`、`file`、`name`。不明な項目は`null`。 |
| `ams` | `current_tray`と`units`。AMS情報が未取得なら`null`。 |
| `start` | 最後の開始要求。未要求は`null`。`id`、`plate_id`、`job_id`、`ams_slot`、`phase`、`message`、開始オプション`options`。 |
| `external_spool` | 外部スプール（`vt_tray`）の`material`・`color`など。報告がなければ`null`。 |
| `live` | 実況。下表。全状態に差分を合成した値から作り、不明な項目は`null`です。 |
| `firmware` | 接続ごとに要求した`get_version`の応答。モジュールの`name`・`sw_ver`・`hw_ver`。未取得は`null`。 |
| `descriptions` | 報告中の`print.error`（`0300-4000`形式）とHMSコードの[公式の説明](#エラーコードの説明)。コードをキーにし、表にないコードは含めません。 |

| `live`の項目 | 内容 |
| --- | --- |
| `temperatures` | `nozzle`・`nozzle_target`・`bed`・`bed_target`・`chamber`（℃）。 |
| `layer` | `current`・`total`。 |
| `speed` | `level`（1静音、2標準、3スポーツ、4ルーディクラス）と`percent`。 |
| `fans` | `part`・`aux`・`chamber`・`heatbreak`（%、本体の0〜15段を換算）。 |
| `light`、`camera` | 照明の点灯、録画`recording`・タイムラプス`timelapse`の有効状態。 |
| `sdcard`、`wifi_signal`、`stage` | SDカードの有無、Wi-Fiの強さ、印刷段階の番号。 |
| `skipped_objects` | 本体がスキップしたオブジェクトID。 |
| `hms` | HMSコード（`0300_0D00_0001_0004`形式）。 |
| `options` | `auto_recovery`、`sound`（本体が非対応なら`null`）、`remain_detection`、`motor_noise_calibration`。 |

`print.state`は機器の文字列です。未知の値、`PAUSE`、`FAILED`、状態不明を待機中と扱いません。
`ready_to_print`は機器側の状態条件を表し、造形物を除去したかどうかは判定しません。

### エラーコードの説明

`print_error`・開始拒否の`err_code`・HMSの説明は、Bambu Labが公開している表から引きます。
BambuStudioと同じ`https://e.bambulab.com/query.php`へ、言語（`ja`）と機種（シリアル番号の先頭3文字、P1Sは`01P`）だけを送って取得します。
シリアル番号の残り・アクセスコード・印刷内容は送りません。応答は`PLATES_DIR/codes/`へ保存し、再起動後と取得先へ届かない間も使います。
保存から7日で取り直し、失敗したら1時間後に再試行します。取得できなくても印刷・キュー・通知は止まらず、コードだけを表示します。
取得先は`BAMBU_ERROR_TABLE_URL`で差し替えられます。`off`を指定すると取得せず、保存済みの表だけを使います。

AMSの各unitは`id`、`humidity`、`trays`を持ちます。湿度は機器が返す段階値で、百分率ではありません。
trayは`id`、`present`、`material`、`color`、`remaining_percent`のほか、材料ID・銘柄・タグ・温度範囲・最終観測時刻を持ちます。
台帳との対応と永続化は[材料管理ガイド](filaments.md)を参照してください。
在席状態が不明なら`present`は`null`、空のトレイでは材料情報を解除します。色はRRGGBBAAです。
在席は本体の`tray_exist_bits`だけで判断します。電源投入後の読取中はIDだけのtrayが届きますが、それは材料情報が未取得という意味で、取り外しとは扱いません。差分では変化のないビットが省略されるため、読み取られたtrayの材料はそのまま反映します。
AMS IDは0〜255を保持し、各trayは0〜3です。在席ビットで確認できるのは従来AMSのunit 0〜3です。
未確認のIDは印刷用の選択肢へ加えません。
`current_tray`は`unit × 4 + tray`、254は外部スプール、255は選択なしです。

部分更新では未報告の値を保持し、トレイはIDごとに更新します。全状態の受信では以前の値をリセットします。
通信断では印刷可能の判定を解除し、再接続後も新しい全状態を要求します。以前の要求は再送しません。
再接続は5秒おき、接続タイムアウトは8秒です。購読済みで未同期または`stale`となった場合は5秒おきに全状態を再要求し、20秒同期できなければ接続を切り直します。
報告が60秒以上途切れた状態は`stale`です。その後に差分だけを受けても同期完了へ戻しません。

## 本体の操作API

`POST /api/printers/{id}/control`は本体へ操作を1件送り、本体の応答を返します。
他のAPIと同じアクセス境界で提供し、同期済みの接続がなければ409で送りません。値の範囲外は400、未知の操作は422です。

```sh
curl -X POST -H 'Content-Type: application/json' -d '{"action":"pause"}' http://127.0.0.1:3000/api/printers/PRINTER_ID/control
```

応答は`{"reply":"success"|"rejected"|"none","reason":...}`です。`rejected`は本体の拒否、`none`は10秒以内に応答がないか接続が切れた状態で、送信済みです。
結果は後続の[状態](#状態api)で確認します。操作は自動で再送しません。送った操作と応答は[通信記録](#通信記録api)に残ります。

| `action` | 項目 | 本体への命令 |
| --- | --- | --- |
| `pause`・`resume`・`stop` | なし | 現在の印刷の一時停止・再開・停止。 |
| `speed` | `level` 1〜4 | `print_speed`。 |
| `light` | `on` | チャンバー照明（`ledctrl`）。 |
| `nozzle_temperature`・`bed_temperature` | `celsius`（0〜300、0〜120） | `M104`・`M140`。 |
| `fan` | `fan`（`part`・`aux`・`chamber`）、`percent` 0〜100 | `M106 P1/P2/P3`。 |
| `home`・`move`・`extrude` | `move`は`axis`（`X`・`Y`・`Z`）と`mm`、`extrude`は`mm`（±1〜50） | BambuStudioの軸操作と同じG-code。A1系はY・Zを反転します。 |
| `load`・`unload` | `load`は`tray`（0〜15、外部254）、両方`celsius`（150〜300） | `ams_change_filament`。 |
| `ams` | `step`（`resume`・`reset`・`done`） | AMS・給材エラー後の`ams_control`。 |
| `tray_setting` | `tray`、`material`、`color`（RRGGBBAA）、`profile_id`、`temperature_min`・`temperature_max` | 本体へトレイの材料を伝える`ams_filament_setting`。 |
| `read_tray` | `tray` 0〜15 | RFIDの再読取（`M620 R`）。 |
| `auto_recovery`・`sound` | `on` | `print_option`。 |
| `ams_reading` | `on_insert`、`on_power_up`、`remain` | `ams_user_setting`。 |
| `recording`・`timelapse` | `on` | カメラの録画・タイムラプス。 |
| `calibrate` | `bed_leveling`、`vibration`、`motor_noise`（1つ以上） | `calibration`。 |
| `skip_objects` | `objects`（ID配列） | 現在ジョブの`objects`にあるIDを指定します。 |
| `clear_error` | `code` | `clean_print_error`。 |
| `version` | なし | `get_version`。 |

`GET /api/printers/{id}/camera`はLANカメラの静止画をJPEGで返します（キャッシュなし）。本体へ接続できなければ502、10秒以内に画像がなければ504です。
`GET /api/printers/{id}/files?path=/timelapse`はSDカードの一覧（`name`・`path`・`size`・`directory`・`modified`）、
`GET /api/printers/{id}/files/content?path=...`はファイル本体（最大512MiB）、`DELETE /api/printers/{id}/files?path=...`は削除です。
パスは`/`から始め、`..`や制御文字を含めません。印刷データの転送中は409です。
対応する機能と根拠は[機能対応表](printer-capabilities.md)を参照してください。

## 診断API

`GET /api/printers/{id}/diagnostics`は、DBへ入らずに「本体が何を報告し、どの記録と条件が復旧を止めているか」を調べる読み取り専用のJSONです。
他のAPIと同じアクセス境界で提供します。状態・AMS・DB・キュー世代を変更せず、MQTTも送りません。未登録のIDは404、DBを読めない場合は503です。

| 項目 | 内容 |
| --- | --- |
| `observed_at`、`version`、`service_epoch`、`printer_id`、`queue_generation` | 取得時刻（Unix秒）、アプリ版、プロセスごとのキューepoch、対象、キュー世代。 |
| `connection` | `state`（状態APIと同じ）、接続`epoch`、`connected_at`・`disconnected_at`、`disconnect_reason`、同期までの連続失敗数`failures`、接続後の初回同期`synchronized_at`、最新の全状態`snapshot_at`、最新報告`report_at`、`synchronized`。未観測は`null`。 |
| `printer` | 本体の`state`、`error`（`0300-8010`形式）、対象識別子`name`・`file`、`ready_to_print`。 |
| `job`、`recovery_attempt` | DBの現在ジョブ（`id`、`state`、`attempt_id`、`last_error`）と、削除後の継続に使う停止対象。 |
| `attempt.memory`、`attempt.stored` | メモリとDBの試行。`phase`、`message`、`sent_at`、`observed_printing`、`connection_lost`、停止証拠`failure`。 |
| `decision` | キューAPIと同じ判定の`allowed`（next/retry/discard）と`reasons`、参照した根拠`evidence`（`fresh`、`full_snapshot`、`current_connection`、`identity`＝`none`/`target`/`other`、`terminal`）。 |
| `saves` | 最後の保存失敗（`at`、`operation`＝`attempt`/`ams`、`kind`）、失敗中か、連続回数。メモリとDBが食い違う手掛かり。 |
| `upload_failure` | 最後のFTPS失敗の時刻と段階（`tls`、`connect`、`login`、`protection`、`binary_mode`、`transfer`、`size`、`timeout`）。 |
| `observation` | 起動後の受信報告数`reports`、採用しなかった数`ignored`と最後の理由`last_ignored`、`ams`キーを含む採用報告数`ams_reports`と最終時刻`ams_report_at`、最後のAMSビット`ams_bits`（`exist`、`reading`、`read_done`）、最後の全状態要求`snapshot_request`（`at`、`trigger`＝`subscribed`/`refresh`、`sent`）。 |

時刻は取得した瞬間のメモリとDBの値で、観測の世代は`queue_generation`と`connection.epoch`で区別します。
アクセスコード・証明書・Webhook URL・MQTTパケット・G-codeやモデルは返しません。任意のSQLやファイル読取り、復旧操作の入口にはなりません。

## 通信記録API

`GET /api/journal`は、本体との通信とアプリの警告を記録順に返します。本番で何が届き、何を送ったかを、別の端末からcurlやブラウザで確認できます。
他のAPIと同じアクセス境界で提供し、読み取り専用です。画面やMCPからは使いません。

```sh
curl 'http://127.0.0.1:3000/api/journal?printer=p1&kind=report&limit=20'
```

| 引数 | 内容 |
| --- | --- |
| `printer` | プリンターID。CLIの記録は空文字列です。 |
| `kind` | `report`（受信報告）、`request`（送信要求）、`connection`、`ftps`、`cli`、`log`。 |
| `direction` | `in`（受信）または`out`（送信）。`report`と`request`だけが方向を持ちます。 |
| `since`、`until` | Unixミリ秒。両端を含みます。 |
| `limit` | 1〜1000件、既定100件。条件に合う新しい側から数え、古い順に返します。 |

応答は`{"entries":[...],"truncated":bool}`です。`truncated`が`true`なら、より古い記録が残っています。最初の記録の`at`より前を`until`に指定して遡ります。
不正な引数は400です。各記録は連番`seq`、時刻`at`（Unixミリ秒）、`printer`、接続`epoch`、`kind`と内容`body`を持ちます。

| `kind` | `body` |
| --- | --- |
| `report` | 受信したJSONそのもの（JSONでなければ文字列）。 |
| `request` | 送信した要求（全状態要求、印刷開始、自動補充の設定。`sequence_id`を含む）。`queued`は送信キューへ入ったか。 |
| `connection` | `event`＝`connected`、`subscribed`（`ok`）、`disconnected`（[ログ](#ログ)と同じ`reason`、TLSの失敗なら`detail`）。 |
| `ftps` | `event`＝`upload`（`file`、`bytes`）、`result`（失敗段階`failed_stage`、成功なら`null`）。 |
| `cli` | OrcaSlicerの`plate`、`phase`、終了状態`status`（`timeout`を含む）、所要秒`seconds`、標準出力・標準エラーの末尾2KiB。 |
| `log` | アプリのwarn以上のログ。`level`、`target`、各項目と`message`。 |

記録は`PLATES_DIR`の`journal/`へJSON Linesで書き、再起動後も残ります。SQLiteやそのバックアップには含みません。
合計は`JOURNAL_MAX_BYTES`（既定128MiB）以下で、8分割したファイルを古いものから削除します。起動ごとに新しいファイルから書き始めます。

アクセスコード・Webhook URLの値と、名前に`access_code`・`password`・`passwd`を含む項目は`[redacted]`へ置き換えてから保存します。
証明書、G-codeやモデルの中身、通信ライブラリ自身のログ（CONNECTの認証情報を含み得るため）は記録しません。
受信報告はタグUID、tray UUIDなど本体が送った値をそのまま含みます。

### 本番の記録を再現する

`orca_server::journal::reports`は、記録または応答のJSONから受信報告を順に取り出します。
隔離したMQTTの相手からこれを流し直すと、本番で届いた順の報告を開発環境で再現できます。例は`tests/journal.rs`の再生テストです。

## ログ

状態変化は`printer`、`job`、`attempt`、接続`epoch`で関連付けられます。

- `P1 MQTT connected`、`P1 status synchronized`（再接続までの失敗数`failures`、本体の状態とエラー）。
- `P1 MQTT disconnected`は理由`reason`（`closed`、`timeout`、`refused`、`auth`、`tls`、`unreachable`、`keepalive`、`protocol`、`io`、`subscribe`、`publish`、`start_timeout`、`sync_timeout`、`unsynchronized`）付きです。同じ理由の繰り返しは、初回・理由の変化・10分ごとの集約だけを記録します。
- `Print attempt phase changed`（`from`、`to`、理由）、`Queue recovery decision changed`（可否と理由）。
- `Print observation could not be saved`／`saved again`、`AMS observation ...`（保存失敗の分類と回復）。
- `FTPS transfer failed`（失敗段階`stage`）。

AMSの受信から材料割当の保存までは、同じ受信番号`report`で追えます。

- `Full printer report requested`: 全状態要求の契機`trigger`と送信成否`sent`。応答は要求と対応付けられないため、後続の全量受信は時刻で読みます。
- `AMS report applied`: 報告の要約`summary`（`msg`、`full`、`ams`＝`object`/`absent`/`invalid`、存在・読取中・読取済みビット、unitごとのtray形状`loaded`/`empty`/`id_only`/`omitted`、材料・色・プロファイル・残量）と、メモリ上の変化`changes`（前後の`state`＝`present`/`empty`/`unknown`/`absent`、材料・色・プロファイル、識別情報の変化`identity_changed`）。全状態・変化・新しいビットの組合せだけをinfo、変化のない差分はdebugです。
- `AMS report ignored`: 採用しなかった理由`reason`（`disconnected`、`invalid_json`、`invalid_msg`、`unsynchronized_diff`等）。同じ理由の連続はdebugです。
- `AMS assignment changed`: transactionのcommit後に、呼出元`source`（`mqtt`、画面・キュー取得の`status`、`inventory`、`resolve`）、元の報告`report`・`report_at`、スロットごとの割当前後・割当元と理由`reason`（`new_slot`、`identity_changed`、`rematched`、`unreported`）。

「届いていない」と「届いたが変化なし・無視」は、診断APIの`observation.reports`・`ams_reports`・`last_ignored`と、`LOG_LEVEL=debug`での上記debug行で区別します。
これらのログ行にはタグUID、tray UUID、機器シリアル、アクセスコードを出しません。サーバーが受信していないことだけでは、本体の未送信と経路での欠落を区別できません。

## 接続できない場合

`connection`、[診断API](#診断api)の`connection.disconnect_reason`、[通信記録](#通信記録api)の`connection`と`ftps`、サーバーログを確認し、IP・シリアル・アクセスコード・証明書・到達できるポートを照合してください。
ライブラリのログとFTPSの応答は、秘密値の混入を避けるため出さず、安全な分類だけを残します。TLSの失敗はTLSライブラリの説明を`detail`へ残します。

実装は[Bambu Studioの状態処理](https://github.com/bambulab/BambuStudio/blob/77b9dd94d1e3c432d5e74a18ab8de146ccf3b7c7/src/slic3r/GUI/DeviceManager.cpp)と、
[ha-bambulabのLAN接続](https://github.com/greghesp/ha-bambulab/blob/cd67ed90e08561175a831f35b45773fe427996d7/custom_components/bambu_lab/pybambu/bambu_client.py)、
[OpenBambuAPIのP1 report](https://github.com/Doridian/OpenBambuAPI/blob/cc383a2c96576a9f53391c879acfb8dca5c534e4/mqtt.md)を参照しています。
隔離検証の手順は[開発ガイド](development.md#検証)を参照してください。実機のファームウェアによる互換性は接続先で確認してください。

FTPSは[SuppaFTP 12.0.1](https://docs.rs/suppaftp/12.0.1/suppaftp/)のTokio/Rustls実装を使用します（MITまたはApache-2.0）。
印刷命令は[ha-bambulabのproject_file](https://github.com/greghesp/ha-bambulab/blob/cd67ed90e08561175a831f35b45773fe427996d7/custom_components/bambu_lab/pybambu/commands.py)を参照しています。非公開のBambu network pluginは含めません。
