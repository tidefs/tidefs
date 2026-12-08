(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder CachePublish StageDrain SparseFill.
Import ListNotations.

(* One serialized insertion. Membership is tested against the exact retained
   identity; byte authentication and permission to publish are separate. *)
Definition retain {A} limit duplicate (entries:list A) entry :=
  if (limit =? 0) || duplicate then entries else
  (if length entries =? limit then tl entries else entries) ++ [entry].
Theorem retain_at_most_limit {A} limit duplicate (entries:list A) entry :
  length entries <= limit -> length (retain limit duplicate entries entry) <= limit.
Proof.
 intros H. unfold retain. destruct ((limit =? 0) || duplicate) eqn:B; auto.
 apply orb_false_iff in B as [L _]. apply Nat.eqb_neq in L.
 rewrite length_app. destruct (length entries =? limit) eqn:E.
 - apply Nat.eqb_eq in E. destruct entries; simpl in *; lia.
 - apply Nat.eqb_neq in E. simpl. lia.
Qed.
Theorem zero_limit_retains_nothing {A} duplicate (entries:list A) entry :
  length entries <= 0 -> retain 0 duplicate entries entry = [].
Proof. destruct entries; simpl; intros; auto; lia. Qed.

(* The complete map was verified against its logical root. Frame identities
   stand for full canonical references, not bytes supplied by a peer. *)
Record witness := MapAt { map_root:nat; lookup_frame:nat -> option nat }.
Definition select_ref live m ord := if live =? map_root m then lookup_frame m ord else None.
Theorem old_map_cannot_select root m ord : root<>map_root m -> select_ref root m ord=None.
Proof. intro N. unfold select_ref. apply Nat.eqb_neq in N. now rewrite N. Qed.
Theorem metadata_only_has_no_payload at0 rows fs : consume at0 at0 rows fs=true -> fs=[].
Proof. intro H. apply witnessed_exact in H. rewrite H. clear H fs.
 induction rows as [|r rs IH]; [reflexivity|]. simpl. unfold touches.
 assert (((at0 <=? ordinal r) && (ordinal r <? at0))=false) as B.
 { apply andb_false_iff. destruct (Nat.le_gt_cases at0 (ordinal r)); [right;apply Nat.ltb_ge|left;apply Nat.leb_gt]; lia. }
 now rewrite B. Qed.
(* The destination and insertion are one observable transition. Verified is
   the identity after a successful full receive, AEAD and canonical decoding.
   No release or write to the logical map is implied by a local CQ result. *)
Record observable := Seen { dst:nat; installed:list nat }.
Definition publish h g root selected verified posted got full state :=
 if receive posted && same got posted && full && publishable h g root root then
 match selected with Some expected => if expected =? verified then Seen verified (verified::installed state) else state | None=>state end
 else state.
Theorem peer_change_requires_reference h g root m ord verified posted got full s :
 publish h g root (select_ref root m ord) verified posted got full s<>s ->
 got=posted /\ receive posted=true /\ full=true /\ root=map_root m /\ lookup_frame m ord=Some verified /\
 publishable h g root root=true.
Proof. unfold publish,select_ref. destruct (_ && publishable _ _ _ _) eqn:C; [|congruence].
 destruct (root =? map_root m) eqn:R; [|congruence]. destruct (lookup_frame m ord) as [v|] eqn:K; [|congruence].
 destruct (v =? verified) eqn:V; [|congruence]. apply Nat.eqb_eq in R,V. rewrite !andb_true_iff in C.
 destruct C as [[[A B] F] P]. apply same_exact in B. intuition congruence. Qed.
Theorem recalled_peer_neither_copies_nor_installs h closed g root selected verified posted got full s es : g<=closed ->
 publish (run es (recall h closed)) g root selected verified posted got full s=s.
Proof. intro C. unfold publish. rewrite (recalled_fill_cannot_publish h closed g root root es C), andb_false_r. reflexivity. Qed.
