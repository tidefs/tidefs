(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

(* The successful compare/exchange is the admission point. Inline calls do
   not increase the active count; only joined calls release their slots. *)
Definition acquire cap used requested :=
  if used + requested <=? cap then used + requested else used.

Theorem admission_preserves_cap cap used requested :
  used <= cap -> acquire cap used requested <= cap.
Proof. intros H. unfold acquire. destruct (used + requested <=? cap) eqn:E.
  - now apply Nat.leb_le in E.
  - exact H.
Qed.

Theorem join_preserves_cap cap used released :
  used <= cap -> used - released <= cap.
Proof. lia. Qed.

(* The optional CAS checks the total (foreground plus optional) at the
   same point that it debits its one worker. A foreground CAS can use cap. *)
Definition acquire_optional cap used :=
  if S used <? cap then Some (S used) else None.

Theorem optional_acquisition_leaves_one_slot cap used next :
  acquire_optional cap used = Some next -> next = S used /\ S next <= cap.
Proof.
  unfold acquire_optional. destruct (S used <? cap) eqn:E; try discriminate.
  apply Nat.ltb_lt in E. intros [= <-]. lia.
Qed.
