(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive completion := Pending | Failed | Stable.
Inductive reply := Wait | Reopen | Ack.
Definition finish (member : completion) (exact_owner_frontier tail_ok : bool) :=
  match member with
  | Pending => Wait
  | Failed => Reopen
  | Stable => if exact_owner_frontier && tail_ok then Ack else Reopen
  end.

Theorem no_reply_before_final_member_and_store_tail member exact tail :
  finish member exact tail = Ack -> member = Stable /\ exact = true /\ tail = true.
Proof. now destruct member, exact, tail. Qed.

Theorem selected_root_does_not_override_provider_failure exact tail :
  finish Failed exact tail = Reopen.
Proof. reflexivity. Qed.

Print Assumptions no_reply_before_final_member_and_store_tail.
Print Assumptions selected_root_does_not_override_provider_failure.
