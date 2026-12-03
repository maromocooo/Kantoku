---
id: hotkey-resume
---

## 概要
どのアプリを前に出していても、決めたキーボードショートカットを押すと新しい端末が開き、直前に使ったセッションの状態が出る。
作業に戻るまでの手間を、何をしていたか思い出す時間も含めて減らす。

## 要件
- r1: ショートカットは 1 つの組み合わせで、変えられる
- r2: 別のアプリが同じ組み合わせを使っていたら、登録するときに知らせる

## ステップ

### Step 1: ショートカットを登録する
- [manual:os-dialog] s1-c1: `sample-cli hotkey enable` を実行し、OS の確認で入力の監視を許可する → `hotkey: ctrl+alt+r` と出て、OS の設定画面の一覧に sample-cli が入っている
  - covers: r1
  - title: 入力の監視を OS の確認で許可すると、ショートカットが登録されるか
- [auto] s1-c2: 別のプロセスが ctrl+alt+r を先に登録した状態で `sample-cli hotkey enable` を実行する → 終了コード 1 で `already used: ctrl+alt+r` と出る
  - covers: r2

### Step 2: ショートカットで呼び出す
- [auto] s2-c1: 仮想キーボードから ctrl+alt+r を送る → 新しい端末が開き、`sample-cli status` の出力に直前のセッション名が出る
  - covers: r1
- [manual:physical-input] [foundation] s2-c2: ブラウザを前に出した状態で、実キーボードで ctrl+alt+r を押す → 新しい端末が開き、直前のセッション名が出る
  - covers: r1
  - title: ブラウザを前に出したまま、実キーボードのショートカットで直前のセッションを呼び出せるか
