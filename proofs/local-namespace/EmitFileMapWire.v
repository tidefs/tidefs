(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Numbers.DecimalString.
Require Import FileMapWire.
Require Leaf.
Local Open Scope string_scope.
Definition d n := NilZero.string_of_uint (Nat.to_uint n).
Definition expr := "{
    assert!(Tree::FileChunks as u16 == " ++ d file_tag ++ " && Tree::FileChunks.stride() == " ++ d stride ++ " && MAX_PAYLOAD == " ++ d max ++ ");
    " ++ d (Leaf.limit max stride) ++ " * MAX_PAYLOAD
}".
Set Printing Width 2000.
Redirect "file-map-limit" Eval vm_compute in expr.
