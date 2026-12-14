(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One already allocated inode grain, one reserved replacement at a time.
   Tokens stand for exact owner, inode incarnation, placement birth and
   digest. A fresh token and all credits are checked before issue. *)
Inductive Pending := Empty | Issued (token : nat) | Placed (token : nat) | Frozen (token : nat).
Record File := file { selected : nat; pending : Pending; fenced : bool }.
Inductive Reply := Wait | Error | Ok.

Definition set_pending s p := file (selected s) p (fenced s).
Definition complete s token :=
  match pending s with
  | Issued t => if negb (fenced s) && (t =? token) then set_pending s (Placed t) else s
  | _ => s
  end.

Definition visible s :=
  if fenced s then None else
  match pending s with
  | Issued _ => None
  | Placed t | Frozen t => Some t
  | Empty => Some (selected s)
  end.

Definition write_reply s token (synchronous : bool) :=
  if fenced s then Error else if selected s =? token then Ok else
  if synchronous then Wait else
  match pending s with
  | Placed t | Frozen t => if t =? token then Ok else Wait
  | _ => Wait
  end.

(* Owner turns serialize admission, capture and collection. Capture means
   the exact token covered by fsync, a dirty close, or a synchronous WRITE.
   It is not a request to wait for unrelated inodes to become clean. *)
Definition capture s token :=
  match pending s with
  | Placed t => if negb (fenced s) && (t =? token) then set_pending s (Frozen t) else s
  | _ => s
  end.

Definition collect s token (converged : bool) :=
  match pending s with
  | Frozen t =>
      if negb (fenced s) && (t =? token) then
        if converged then file t Empty false else file (selected s) (Frozen t) true
      else s
  | _ => s
  end.

Definition barrier_reply s token := write_reply s token true.
Definition release_handle (s : File) := s.
Definition read_reply s pinned :=
  match visible s with Some now => if now =? pinned then Ok else Wait | None => Wait end.

Theorem no_sync_success_before_selected s token :
  barrier_reply s token = Ok -> selected s = token /\ fenced s = false.
Proof.
  unfold barrier_reply, write_reply. destruct (fenced s) eqn:F; [discriminate|].
  destruct (selected s =? token) eqn:H; [|discriminate].
  intros _. apply Nat.eqb_eq in H. auto.
Qed.

Theorem placed_buffered_write_is_visible old token :
  let s := complete (file old (Issued token) false) token in
  visible s = Some token /\ write_reply s token false = Ok /\ selected s = old.
Proof. cbv -[Nat.eqb]. now rewrite !Nat.eqb_refl; destruct (old =? token). Qed.

Theorem read_collected_from_predecessor_cannot_return_it old token :
  token <> old ->
  read_reply (complete (file old (Issued token) false) token) old = Wait.
Proof. intro H. apply Nat.eqb_neq in H. cbv -[Nat.eqb]. now rewrite !Nat.eqb_refl, H. Qed.

Theorem release_keeps_accepted_grain_and_credit old token :
  pending (release_handle (file old (Placed token) false)) = Placed token /\
  visible (release_handle (file old (Placed token) false)) = Some token.
Proof. split; reflexivity. Qed.

Theorem dirty_close_replies_to_the_exact_captured_write old token :
  old <> token ->
  let s := capture (file old (Placed token) false) token in
  barrier_reply s token = Wait /\
  barrier_reply (collect s token true) token = Ok /\
  barrier_reply (collect s token false) token = Error.
Proof.
  intro H. apply Nat.eqb_neq in H. cbv -[Nat.eqb].
  now rewrite !Nat.eqb_refl, H.
Qed.

Theorem late_other_publication_does_not_spend_grant old token late :
  token <> late -> collect (file old (Frozen token) false) late true = file old (Frozen token) false.
Proof. intro H. apply Nat.eqb_neq in H. cbv -[Nat.eqb]. now rewrite H. Qed.

Theorem failed_publication_retains_the_exact_grant_and_fences old token :
  let s := collect (file old (Frozen token) false) token false in
  pending s = Frozen token /\ visible s = None /\ barrier_reply s token = Error.
Proof. cbv -[Nat.eqb]. now rewrite Nat.eqb_refl. Qed.

(* Recovery reads the selector, not visible. The preceding selector proof
   supplies its winner: an interrupted operation might already have won.
   No new exact image is guaranteed merely because WRITE replied. *)
Example owner_loss_before_any_selector_write :
  let s := complete (file 1 (Issued 2) false) 2 in
  write_reply s 2 false = Ok /\ selected s = 1.
Proof. split; reflexivity. Qed.

Print Assumptions no_sync_success_before_selected.
Print Assumptions placed_buffered_write_is_visible.
Print Assumptions read_collected_from_predecessor_cannot_return_it.
Print Assumptions release_keeps_accepted_grain_and_credit.
Print Assumptions dirty_close_replies_to_the_exact_captured_write.
Print Assumptions late_other_publication_does_not_spend_grant.
Print Assumptions failed_publication_retains_the_exact_grant_and_fences.
