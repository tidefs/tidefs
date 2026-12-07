(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import RootPublication.
Local Open Scope string_scope.
Definition render := rotate_with
  (fun first check => "match NonZeroU64::new(tip.get() - 1) {
    None => " ++ first ++ ",
    Some(prior) => " ++ check "prior" ++ ",
}") "true" (fun g => "pairs[(" ++ g ++ ".get() % 2) as usize].primary == RootCopy::Valid(" ++ g ++ ")").
Set Printing Width 1000.
Redirect "may-rotate" Eval vm_compute in render.
