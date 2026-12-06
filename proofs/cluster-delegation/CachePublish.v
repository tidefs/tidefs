(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder StageDrain.
Import ListNotations.

(* The recovered map and the pinned grant must agree; the cache only holds
   immutable content, not authority. Here a view is an opaque identity, not a
   proof of digest collision resistance. The lock makes this check and the two
   effects (copy + install) one step relative to recall. *)
Definition publishable h g (selected staged:nat) := (stopped h <? g) &&
  match resident h with
  | Some s => (serial (ticket s) =? g) &&
      match right (ticket s) with Read => selected =? staged | Write => false end
  | None => false end.
Lemma floor_step h e : stopped h <= stopped (step h e).
Proof. destruct e as [t|r|r m i|r i]; simpl.
 - unfold offer. destruct (resident h); [lia|]. destruct (_ <? _); simpl; lia.
 - unfold recall. rewrite settled_floor; lia.
 - destruct (begin_use _ _ _ _) as [n|] eqn:E; [|lia].
   apply begin_exact in E as (s & _ & _ & _ & _ & _ & ->). simpl; lia.
 - unfold end_use. destruct (resident h); [|lia]. destruct (_ =? _); [rewrite settled_floor|]; lia.
Qed.
Lemma floor_history h es : stopped h <= stopped (run es h).
Proof. revert h; induction es as [|e es IH]; simpl; [lia|]. intros. eapply Nat.le_trans; [apply floor_step|apply IH]. Qed.
Theorem recalled_fill_cannot_publish h recalled serial selected staged events : serial <= recalled ->
  publishable (run events (recall h recalled)) serial selected staged = false.
Proof. intros L. pose proof (floor_history (recall h recalled) events) as F.
 unfold recall at 1 in F. rewrite settled_floor in F. unfold publishable.
 assert ((stopped (run events (recall h recalled)) <? serial) = false) as B by (apply Nat.ltb_ge; lia).
 rewrite B; reflexivity. Qed.
Theorem publish_requires_read_view h g a b : publishable h g a b = true ->
 a = b /\ exists s, resident h = Some s /\ serial (ticket s) = g /\ right (ticket s) = Read.
Proof. unfold publishable. rewrite andb_true_iff. intros [_ B]. destruct (resident h) as [s|] eqn:S; [|discriminate].
 apply andb_true_iff in B as [G M]. apply Nat.eqb_eq in G. destruct (right (ticket s)) eqn:R; [|discriminate].
 apply Nat.eqb_eq in M. split; auto. exists s; auto. Qed.

(* Local close and a later successful completion linearize separately. A
   leader change itself provides neither event. Other pins may still exist
   after this WR completes; no return or election liveness is implied. *)
Theorem pending_then_late_completion h g id posted selected staged : pinned h g id ->
 can_return (run (trace posted g id Pending [CloseGrant; Again]) h) g = false /\
 publishable (run (trace posted g id Pending [CloseGrant; Successful posted]) h)
   g selected staged = false.
Proof. intro P. split.
 - apply no_matching_completion_no_return; [exact P|simpl; intuition discriminate].
 - change (publishable (run (trace posted g id Pending [Successful posted]) (recall h g))
     g selected staged = false). apply recalled_fill_cannot_publish. lia. Qed.
