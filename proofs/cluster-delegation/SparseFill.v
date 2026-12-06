(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Require Import Holder CachePublish.
Import ListNotations.

(* One validated complete map, not a list supplied by the data source on trust.
   A reference stands for its entire canonical identity. A supplied item is a
   frame which verified against that identity (not an unchecked peer digest).
   Bounds denote the touched chunk ordinals, [lo,hi). *)
Record row := Ref { ordinal:nat; identity:nat }.
Definition touches lo hi r := (lo <=? ordinal r) && (ordinal r <? hi).
Fixpoint consume lo hi rows frames := match rows with
 | [] => match frames with [] => true | _ => false end
 | r::rs => if touches lo hi r then match frames with
   | [] => false | f::fs => (identity r =? f) && consume lo hi rs fs end
   else consume lo hi rs frames end.
Theorem witnessed_exact lo hi rows frames : consume lo hi rows frames=true <->
 frames=map identity (filter (touches lo hi) rows).
Proof. revert frames; induction rows as [|r rs IH]; intros fs; simpl.
 - destruct fs; simpl; intuition congruence.
 - destruct (touches lo hi r); [|apply IH]. destruct fs as [|f fs]; simpl; [intuition congruence|].
   rewrite andb_true_iff,Nat.eqb_eq,IH. intuition congruence. Qed.
Theorem accepted_hole_has_no_allocation lo hi rows : consume lo hi rows []=true ->
 forall r, In r rows -> touches lo hi r=false.
Proof. intros C r I. apply witnessed_exact in C. destruct (touches lo hi r) eqn:T; auto.
 assert (In (identity r) (map identity (filter (touches lo hi) rows))) as M.
 { apply in_map,filter_In. auto. } rewrite <-C in M. contradiction. Qed.
Definition deliver h g selected staged lo hi rows fs :=
 consume lo hi rows fs && publishable h g selected staged.
Theorem verified_frames_cannot_override_recall h stopped_at g selected staged es lo hi rows fs :
 g<=stopped_at -> deliver (run es (recall h stopped_at)) g selected staged lo hi rows fs=false.
Proof. intro G. unfold deliver. rewrite (recalled_fill_cannot_publish h stopped_at g selected staged es G),andb_false_r. reflexivity. Qed.

(* An empty range checks the complete map but cannot import payload from a
   voter. Publishing even that map still consumes the original holder gate. *)
Theorem map_only_requires_no_payload_and_open_grant h g selected staged rows fs :
 deliver h g selected staged 0 0 rows fs=true <-> fs=[] /\ publishable h g selected staged=true.
Proof. unfold deliver. rewrite andb_true_iff,witnessed_exact.
 assert (filter (touches 0 0) rows=[]).
 { induction rows as [|r rs IH]; simpl; auto. }
 rewrite H. simpl. tauto. Qed.

(* The retained maximum is computed over every checked row, even on a
   zero-length read. Row identities abstract full authenticated references;
   version extracts the log index carried by such a reference. *)
Definition map_index (version:row->nat) rows :=
 fold_left (fun high r=>Nat.max high (version r)) rows 0.
Lemma accumulated_index_exact version rows high applied :
 fold_left (fun high (r:row)=>Nat.max high (version r)) rows high<=applied <->
 high<=applied /\ Forall (fun r=>version r<=applied) rows.
Proof. revert high. induction rows as [|r rs IH]; intro high; simpl.
 - split; [intro B; split; [exact B|constructor]|tauto].
 - rewrite IH, Nat.max_lub_iff, Forall_cons_iff. tauto. Qed.
Theorem cached_map_covers_all_rows version rows applied :
 (map_index version rows <=? applied)=true <-> Forall (fun r=>version r<=applied) rows.
Proof. unfold map_index. rewrite Nat.leb_le, accumulated_index_exact.
 split; [tauto|intro H; split; [apply Nat.le_0_l|exact H]]. Qed.
Theorem uncovered_row_refuses_range version rows r applied h g root staged lo hi frames :
 In r rows -> applied<version r ->
 ((map_index version rows <=? applied) && deliver h g root staged lo hi rows frames)=false.
Proof. intros I L. destruct (map_index version rows <=? applied) eqn:B; [|reflexivity].
 apply cached_map_covers_all_rows in B. rewrite Forall_forall in B.
 exfalso. exact (Nat.lt_irrefl _ (Nat.lt_le_trans _ _ _ L (B r I))). Qed.
