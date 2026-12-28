(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith Lia.

Inductive Admission := Inline | Wait | Start | Refuse.
Definition choose (inline queue_room worker_room : bool) : Admission :=
  if inline then Inline else if queue_room then
    if worker_room then Start else Wait
  else Refuse.

Definition fits (current cost limit : nat) : bool := current + cost <=? limit.
Definition execution_room (running limit : nat) (_returned_ports : nat) : bool :=
  fits running 1 limit.

Lemma temporary_saturation_is_not_inline : choose false true false = Wait.
Proof. reflexivity. Qed.
Lemma full_queue_is_not_inline : forall have_worker, choose false false have_worker = Refuse.
Proof. reflexivity. Qed.
Lemma terminal_ports_do_not_block_execution : forall running limit before after,
  execution_room running limit before = execution_room running limit after.
Proof. reflexivity. Qed.
Lemma accepted_bytes_respect_limit : forall current cost limit,
  fits current cost limit = true -> current + cost <= limit.
Proof. intros current cost limit H. now apply Nat.leb_le in H. Qed.


Module PrepaidReturn.
(* A large foreground transfer first takes a port and a wake descriptor.
   Returning transfers move the charge to their result, or keep the port.
   Verification does not ask a saturated ingress queue to admit them. *)
Definition billed (ports images : nat) := ports + images.
Definition transfer (can_move : bool) (p i : nat) :=
  if can_move then (p, S i) else (S p, i).
Theorem no_second_admission can_move p i :
  let r := transfer can_move p i in billed (fst r) (snd r) = billed (S p) i.
Proof. destruct can_move; unfold billed; simpl; lia. Qed.
Theorem bounded_returns p i width :
  p <= 2 * width -> i <= 2 * width -> billed p i <= 4 * width.
Proof. unfold billed; lia. Qed.
Theorem mirror_reuses_one_turn primary other second :
  second <= primary -> primary + other + second <= 2 * (primary + other).
Proof. lia. Qed.
Print Assumptions no_second_admission.
Print Assumptions bounded_returns.
Print Assumptions mirror_reuses_one_turn.
End PrepaidReturn.


Module MirrorContinuation.
(* A mirror holds one physical port and both remaining output duties.
   No later admission occurs at transfer of the secondary. *)
Inductive phase := Unsent | First | Corroborate | Joined.
Definition due p := match p with First => 2 | Corroborate => 1 | _ => 0 end.
Definition post primary mate := if primary && mate then First else Unsent.
Definition advance p := match p with First => Corroborate | Corroborate => Joined | _ => p end.
Theorem both_before_post p m : post p m = First -> p = true /\ m = true.
Proof.
  unfold post. destruct p, m; simpl; intro H; try discriminate.
  split; reflexivity.
Qed.
Theorem one_debit p : due p > 0 -> due p = S (due (advance p)).
Proof. destruct p; simpl; lia. Qed.
Theorem first_cannot_join p m : advance (post p m) <> Joined.
Proof. destruct p, m; discriminate. Qed.
Print Assumptions both_before_post.
Print Assumptions one_debit.
Print Assumptions first_cannot_join.
End MirrorContinuation.
