(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder StageDrain.
Require PeerFrame.
Import ListNotations.

(* The recovered map and the pinned grant must agree; the cache only holds
   immutable content, not authority. Here a view is an opaque identity, not a
   proof of digest collision resistance. The lock makes the check, cache install
   and optional destination copy one step relative to recall. A cache-only
   fill uses the same predicate; a later block publication checks it again. *)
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

(* One prepared, authenticated SEND. The local read gate is checked again at
   submission; Ready is session evidence, not permission to bypass this check.
   The sink's CQ remains its own even if the source cancels its idle use. *)
Definition submit_prepared source grant frame sid setup :=
 if publishable source grant frame frame then
   PeerFrame.apply sid setup (PeerFrame.PostSend sid) else setup.
Theorem recalled_source_preserves_setup_and_pending_sink source sg src_events frame sid setup
 sink rg id posted reports : pinned sink rg id ->
 Forall (fun r => classify_discard true posted r <> Successful posted) reports ->
 submit_prepared (run src_events (recall source sg)) sg frame sid setup=setup /\
 can_return (run (trace posted rg id Pending (map (classify_discard true posted) reports)) sink) rg=false.
Proof. intros P H. split.
 - unfold submit_prepared. rewrite recalled_fill_cannot_publish by lia. reflexivity.
 - now apply discard_without_evidence_keeps_pin. Qed.

(* A private result has no pending residency change. It may skip the cache
   guard, but it takes the same holder gate as a result that installs a fill. *)
Definition publish_private {A : Type} h grant selected staged (destination checked : A) :=
  if publishable h grant selected staged then checked else destination.

Theorem no_fill_recall_preserves_destination (A : Type) h grant selected staged events
  (destination checked : A) :
  publish_private (run events (recall h grant)) grant selected staged destination checked = destination.
Proof. unfold publish_private. now rewrite recalled_fill_cannot_publish by lia. Qed.
