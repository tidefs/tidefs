(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.

(* The executor's charge and the consumer's interest are independent.
   A terminal notification is emitted regardless of consumer interest. *)
Inductive Work := Refused | Accepted | Returned | Joined.

Definition cancel (work : Work) (consumer : bool) : Work * bool :=
  (work, false).

Definition charged (work : Work) : bool :=
  match work with Accepted | Returned => true | _ => false end.

Definition finish (work : Work) : Work * bool :=
  match work with Accepted => (Returned, true) | _ => (work, false) end.

Definition join (work : Work) : Work :=
  match work with Returned => Joined | _ => work end.

Definition collect (work : Work) (consumer : bool) : bool * bool :=
  match work with Returned | Joined => (consumer, false) | _ => (false, consumer) end.

Lemma cancel_before_terminal_keeps_the_grant :
  charged (fst (cancel Accepted true)) = true.
Proof. reflexivity. Qed.

Lemma cancellation_does_not_prevent_notification :
  finish (fst (cancel Accepted true)) = (Returned, true).
Proof. reflexivity. Qed.

Lemma terminal_is_not_join : charged (fst (finish Accepted)) = true.
Proof. reflexivity. Qed.

Lemma exact_join_releases_the_grant : charged (join (fst (finish Accepted))) = false.
Proof. reflexivity. Qed.

Lemma a_refusal_has_no_late_effect : finish Refused = (Refused, false).
Proof. reflexivity. Qed.

Lemma no_double_notification : snd (finish (fst (finish Accepted))) = false.
Proof. reflexivity. Qed.

Lemma no_double_collection : forall w,
  fst (collect w (snd (collect w true))) = false.
Proof. destruct w; reflexivity. Qed.
