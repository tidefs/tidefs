(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Strings.String Strings.Ascii Lists.List NArith.NArith Numbers.DecimalString.
Require Import PositionRead.
Import ListNotations.
Local Open Scope string_scope.
Definition dec n := NilZero.string_of_uint (N.to_uint n).
Definition lines := String.concat (String (ascii_of_nat 10) EmptyString).
Definition variant b := match b with Command=>"Consumer" | Receipt=>"ReceiptConsumer"
 | Produced=>"CompletionProducer" | Credited=>"CompletionConsumer" | Decided=>"Admission" end.
Definition rust_arm b := "    Position::" ++ variant b ++ " => (" ++ dec (offset b Low) ++ ", " ++
  dec (offset b High) ++ "),".
Definition rust := lines (["match position {"] ++ map rust_arm banks ++ ["}";""])%list.
Set Printing Width 100000.
Redirect "position_rust" Eval vm_compute in rust.
