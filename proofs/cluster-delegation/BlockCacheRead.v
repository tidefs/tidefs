(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Require Import Holder CachePublish SparseFill PairLookup.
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
(* Residency is indexed by (pool, full canonical reference). A verified map
   for this pool does not import entries from a different pool. *)
Definition resident_payload (entries:list (nat*nat)) pool frame :=
 existsb (fun e => (fst e =? pool) && (snd e =? frame)) entries.
Theorem foreign_pool_cannot_supply_block lo hi rows r h g root view pool entries :
 In r rows -> touches lo hi r=true -> ~ In (pool,identity r) entries ->
 complete_block h g root view (required lo hi (Some rows)) (resident_payload entries pool)=None.
Proof. intros I T M. apply (missing_allocation_refuses _ _ _ r); auto.
 unfold resident_payload. destruct (existsb _ entries) eqn:E; [|reflexivity].
 apply existsb_exists in E as [[p f] [InE Eq]]. apply andb_true_iff in Eq as [P F].
 simpl in P,F. apply Nat.eqb_eq in P,F. subst. contradiction. Qed.

Theorem late_block_refuses h closed g root view need present es : g<=closed ->
 complete_block (run es (recall h closed)) g root view need present=None.
Proof. intro C. unfold complete_block. destruct need as [rs|]; auto.
 now rewrite (recalled_fill_cannot_publish h closed g root view es C), andb_false_r. Qed.

(* The same captured frames can back two reads. Only the reader whose gate
   is closed loses publication, even if it staged everything before recall. *)
Theorem shared_frames_separate_reader_gates a ga closed es b gb root refs present :
 ga<=closed -> Forall (fun n=>present n=true) refs ->
 complete_block (run es (recall a closed)) ga root root (Some refs) present=None /\
 (complete_block b gb root root (Some refs) present=Some refs <->
  publishable b gb root root=true).
Proof. intros C F. split; [now apply late_block_refuses|].
 rewrite complete_block_exact. tauto. Qed.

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

(* A sink chooses one missing reference while holding its gate. The transport
   runs after the choice, not under the gate. Selection neither posts an IO
   nor licenses a later selection or publication. *)
Definition next_demand h g root view (pending:list nat) (resident:nat->bool) :=
 if publishable h g root view then find (fun r=>negb (resident r)) pending else None.
Theorem rechecked_demand_witness h g root view pending resident r :
 next_demand h g root view pending resident=Some r ->
 publishable h g root view=true /\ In r pending /\ resident r=false.
Proof. unfold next_demand. destruct (publishable h g root view); [|discriminate].
 intro F; apply find_some in F as [I M]. apply negb_true_iff in M; auto. Qed.
Theorem open_read_needs_no_demand h g root view pending resident :
 publishable h g root view=true -> (next_demand h g root view pending resident=None <->
 Forall (fun r=>resident r=true) pending).
Proof. intro P; unfold next_demand; rewrite P. induction pending as [|r rs IH]; simpl.
 - split; auto.
 - rewrite Forall_cons_iff. destruct (resident r); simpl; intuition congruence. Qed.
Theorem recall_between_demands_stops_read h g root view first rest closed es need evidence before now :
 next_demand h g root view (first::rest) before=Some first -> g<=closed ->
 let after := run es (recall h closed) in
 publishable h g root view=true /\ next_demand after g root view rest now=None /\
 complete_block after g root view need evidence=None.
Proof. intros first_ok C; simpl. split.
 - exact (proj1 (rechecked_demand_witness _ _ _ _ _ _ _ first_ok)).
 - split.
   + unfold next_demand. now rewrite (recalled_fill_cannot_publish h closed g root view es C).
   + now apply late_block_refuses.
Qed.

(* The absence is a decision about a pair, not a hole in the logical volume
   or a recall of the sink. The next block has its own cache and gate checks;
   both may have changed since the refused demand. *)
Theorem checked_miss_separates_block_results attempts sink src cert g idx digest
    h lo hi rows missing resident later next_need next_resident :
 observe_pair attempts sink src cert g idx digest Sink=Some None ->
 In missing rows -> touches lo hi missing=true -> resident (identity missing)=false ->
 (exists t, In (Validated t) attempts /\ lookup t sink src cert g idx digest Sink=None) /\
 complete_block h g digest digest (required lo hi (Some rows)) resident=None /\
 (forall staged refs, complete_block later g digest staged next_need next_resident=Some refs <->
    next_need=Some refs /\ Forall (fun n=>next_resident n=true) refs /\ publishable later g digest staged=true).
Proof. intros A M T P. split.
 - exact (checked_decision_witness _ _ _ _ _ _ _ _ _ A).
 - split; [eapply missing_allocation_refuses; eauto | intros; apply complete_block_exact]. Qed.

(* Losing all lookup routes is not a checked negative or a sparse hole. It
   changes neither the resident frames nor the holder's publication gate. *)
Theorem interrupted_lookup_separates_block_results n sink src cert g idx digest
    h lo hi rows missing resident refs :
 In missing rows -> touches lo hi missing=true -> resident (identity missing)=false ->
 Forall (fun r=>resident r=true) refs -> publishable h g digest digest=true ->
 observe_pair (repeat Interrupted n) sink src cert g idx digest Sink=None /\
 complete_block h g digest digest (required lo hi (Some rows)) resident=None /\
 complete_block h g digest digest (Some refs) resident=Some refs.
Proof. intros M T A R P. split.
 - induction n; simpl; auto.
 - split; [eapply missing_allocation_refuses; eauto | apply complete_block_exact; auto]. Qed.

(* One selected frame was still missing when a pair lookup started. A checked
   negative supplies no bytes; inspect one actual cache snapshot at capture.
   All earlier captured slices are private and need not remain resident. *)
Theorem last_missing_capture_decides_block h g root view refs missing before now :
 In missing refs -> captured before missing=false ->
 Forall (fun n=>n=missing \/ captured before n=true) refs ->
 (complete_block h g root view (Some refs) (captured (now::before))=Some refs <->
  In missing now /\ publishable h g root view=true).
Proof. intros M B Other. rewrite complete_block_exact. split.
 - intros [_ [All P]]. split; auto. rewrite Forall_forall in All.
   specialize (All _ M). change (existsb (Nat.eqb missing) now || captured before missing=true) in All.
   rewrite B,orb_false_r in All. apply existsb_exists in All as [n [I E]].
   apply Nat.eqb_eq in E. now subst n.
 - intros [I P]. split; auto. split; auto. rewrite Forall_forall in Other |- *.
   intros n N. change (existsb (Nat.eqb n) now || captured before n=true).
   apply orb_true_iff. destruct (Other n N) as [->|A]; auto. left.
   apply existsb_exists. exists missing. split; auto using Nat.eqb_refl. Qed.

(* A fill is not a capture: in a single-slot cache A requested head, but
   only saw tail after B installed it. B captured head before eviction.
   A fresh A read can capture tail first, then head, under its own gate. *)
Theorem eviction_between_fill_and_capture h g view a b : a<>b ->
 publishable h g view view=true ->
 let block := complete_block h g view view (Some [a;b]) in
 block (captured [[b]])=None /\ block (captured [[a];[b]])=Some [a;b] /\
 block (captured [[b];[a]])=Some [a;b].
Proof. intros Ne G; cbv zeta. split.
 - unfold complete_block. simpl. rewrite (proj2 (Nat.eqb_neq a b) Ne). reflexivity.
 - split; [now apply single_slot_snapshots_suffice|].
   apply complete_block_exact. split; [reflexivity|]. split; [|exact G].
   constructor; [|constructor;[|constructor]]; unfold captured; simpl;
   rewrite Nat.eqb_refl; repeat rewrite orb_true_r; reflexivity. Qed.
