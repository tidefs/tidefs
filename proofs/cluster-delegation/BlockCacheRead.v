(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Require Import Holder CachePublish SparseFill.
Import ListNotations.
(* An installed map supplies the entire list of allocated frame identities in
   the requested block. None means unknown, not a sparse block. A cache entry
   denotes a fully verified immutable payload; a producer response is not one. *)
Definition required lo hi (m:option (list row)) :=
 option_map (fun rows=>map identity (filter (touches lo hi) rows)) m.
Definition complete_block h g selected staged (need:option (list nat)) (present:nat->bool) :=
 match need with None=>None | Some refs=>
 if forallb present refs && publishable h g selected staged then Some refs else None end.
Theorem complete_block_exact h g root view need present refs :
 complete_block h g root view need present=Some refs <->
 need=Some refs /\ Forall (fun n=>present n=true) refs /\ publishable h g root view=true.
Proof. unfold complete_block. destruct need as [ns|]; [|intuition congruence].
 destruct (forallb present ns && publishable h g root view) eqn:E.
 - apply andb_true_iff in E as [P Q]. split; [intros [= <-]|intros [X _];congruence].
   repeat split; auto. apply Forall_forall. now apply forallb_forall.
 - split; [discriminate|]. intros [[= <-] [P Q]]. rewrite Q,andb_true_r in E.
   rewrite Forall_forall in P. assert (forallb present ns=true) by (apply forallb_forall;exact P). congruence.
Qed.
Theorem missing_allocation_refuses lo hi rows r h g root view present : In r rows ->
 touches lo hi r=true -> present (identity r)=false ->
 complete_block h g root view (required lo hi (Some rows)) present=None.
Proof. intros I T M. destruct (complete_block h g root view (required lo hi (Some rows)) present) as [xs|] eqn:E; auto.
 apply complete_block_exact in E as [R [P _]]. simpl in R. inversion R; subst.
 rewrite Forall_forall in P. assert (In (identity r) (map identity (filter (touches lo hi) rows))) as A.
 { apply in_map,filter_In. auto. } specialize (P _ A). congruence. Qed.
Theorem late_block_refuses h closed g root view need present es : g<=closed ->
 complete_block (run es (recall h closed)) g root view need present=None.
Proof. intro C. unfold complete_block. destruct need as [rs|]; auto.
 now rewrite (recalled_fill_cannot_publish h closed g root view es C), andb_false_r. Qed.

(* Each observation is a snapshot of verified frame identities in the cache,
   including the initial snapshot before demand fetch. Only private captured
   slices persist between snapshots; no resident-cache union is required. *)
Definition captured (snapshots:list (list nat)) r :=
 existsb (fun entries=>existsb (Nat.eqb r) entries) snapshots.
Theorem assembled_block_has_witness h g root view need snapshots refs :
 complete_block h g root view need (captured snapshots)=Some refs ->
 need=Some refs /\ publishable h g root view=true /\
 (forall r, In r refs -> exists entries, In entries snapshots /\ In r entries).
Proof. rewrite complete_block_exact. intros [N [W P]]. repeat split; auto.
 intros r I. rewrite Forall_forall in W. specialize (W _ I). unfold captured in W.
 apply existsb_exists in W as [entries [E F]]. apply existsb_exists in F as [x [X Hx]].
 apply Nat.eqb_eq in Hx; subst x. eauto. Qed.
Theorem single_slot_snapshots_suffice h g root view a b : publishable h g root view=true ->
 complete_block h g root view (Some [a;b]) (captured [[a];[b]])=Some [a;b].
Proof. intro P. apply complete_block_exact. split; [reflexivity|]. split; [|exact P].
 constructor; [|constructor;[|constructor]]; unfold captured; simpl;
 rewrite Nat.eqb_refl; repeat rewrite orb_true_r; reflexivity. Qed.
