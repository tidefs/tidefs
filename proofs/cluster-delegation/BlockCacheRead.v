(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder CachePublish PairLookup.
Import ListNotations.
(* The checked witness supplies the exact fragment identities. None means
   unknown, not zeroes. A cache entry denotes a verified immutable payload. *)
Definition complete_block h g selected staged (need:option (list nat)) (present:nat->bool) :=
 match need with None=>None | Some refs=>
 if forallb present refs && publishable h g selected staged then Some refs else None end.

(* Equality means the complete reference of the canonical zero encoding,
   not a hint about allocation. A missing witness or either mismatch must
   not synthesize a block. As with a resident hit, delivery checks the gate. *)
Definition zero_reply h g root view (witness : option (bool * bool)) :=
  match witness with
  | Some (true, true) => publishable h g root view
  | _ => false
  end.

Theorem zero_reply_requires_both_references_and_gate h g root view witness :
  zero_reply h g root view witness = true <->
  witness = Some (true, true) /\ publishable h g root view = true.
Proof. destruct witness as [[[|] [|]]|]; simpl; intuition congruence. Qed.
Print Assumptions zero_reply_requires_both_references_and_gate.

(* Synthesis supplies only the matching fragment, not its sibling.
   An absent witness supplies neither. *)
Definition mixed_zero_reply h g root view (witness : option bool) other_verified :=
  match witness with
  | Some true => other_verified && publishable h g root view
  | _ => false
  end.

Theorem mixed_zero_reply_requires_exact_fragment_and_verified_sibling h g root view witness sibling :
  mixed_zero_reply h g root view witness sibling = true <->
  witness = Some true /\ sibling = true /\ publishable h g root view = true.
Proof. destruct witness as [[|]|]; cbn; rewrite ?andb_true_iff; intuition congruence. Qed.
Print Assumptions mixed_zero_reply_requires_exact_fragment_and_verified_sibling.

(* Successful immutable payload verification is required for delivery even
   when no copy will be built for admission. Retention can only add a private
   candidate; it cannot change the delivery gate. *)
Definition stage_fill (retain hit verified : bool) := retain && negb hit && verified.
Theorem bypass_stages_no_fill hit verified : stage_fill false hit verified = false.
Proof. reflexivity. Qed.
Theorem staged_fill_is_verified_miss retain hit verified :
  stage_fill retain hit verified = true -> retain = true /\ hit = false /\ verified = true.
Proof. destruct retain, hit, verified; cbn; intuition discriminate. Qed.

(* A verified miss only names a slice of the private result. The cache
   allocates after checking the live gate, current limit, and duplicate key.
   If full, it drops an owned buffer before allocating the new one. *)
Definition allocate_fill open staged duplicate limit :=
  open && staged && negb duplicate && (0 <? limit).
Definition before_fill occupied limit := if occupied =? limit then pred occupied else occupied.

Theorem no_allocation_after_closed_gate staged duplicate limit :
  allocate_fill false staged duplicate limit = false.
Proof. reflexivity. Qed.

Theorem admitted_fill_fits_before_allocation open staged duplicate occupied limit :
  occupied <= limit -> allocate_fill open staged duplicate limit = true ->
  S (before_fill occupied limit) <= limit.
Proof.
  unfold allocate_fill, before_fill. rewrite !andb_true_iff, Nat.ltb_lt.
  intros Bound [_ Positive]. destruct (occupied =? limit) eqn:E.
  - apply Nat.eqb_eq in E. subst. destruct limit; [inversion Positive | apply Nat.le_refl].
  - apply Nat.eqb_neq in E. apply Nat.lt_eq_cases in Bound as [Less | Equal]; auto; contradiction.
Qed.

(* The entry table starts empty. It expands only at an admitted fill and
   is dropped when retention is disabled. A nonzero limit alone allocates
   nothing; raising the limit need not move existing entries yet. *)
Definition table_after_fill open staged duplicate limit capacity :=
  if allocate_fill open staged duplicate limit then Nat.max limit capacity else capacity.
Definition table_after_limit limit capacity :=
  if limit =? 0 then 0 else capacity.

Theorem bypass_never_allocates_table open staged duplicate :
  table_after_fill open staged duplicate 0 0 = 0.
Proof. now destruct open, staged, duplicate. Qed.

Theorem fill_without_publication_keeps_table staged duplicate limit capacity :
  table_after_fill false staged duplicate limit capacity = capacity.
Proof. reflexivity. Qed.

Theorem disabling_retention_releases_table capacity :
  table_after_limit 0 capacity = 0.
Proof. reflexivity. Qed.

(* A one-frame cache keeps a resident fragment already used by this exact
   block. Otherwise it admits at most the first verified staged miss. *)
Definition single_slot_fill open paired (staged : list nat) :=
  if open && negb paired then hd_error staged else None.

Theorem single_slot_keeps_matching_fragment open staged :
  single_slot_fill open true staged = None.
Proof. destruct open; reflexivity. Qed.

Theorem single_slot_fills_only_first_open_miss open paired staged frame :
  single_slot_fill open paired staged = Some frame ->
  open = true /\ paired = false /\ exists rest, staged = frame :: rest.
Proof. destruct open, paired, staged; simpl; try discriminate.
  intros [= <-]. repeat split; eauto. Qed.

(* One insertion into a full cache with unique keys. Each key represents
   the complete (Pool, FrameRef), not an ordinal or digest. *)
Definition replace_full (sibling : option nat) (resident : list nat) frame :=
  match resident with
  | oldest :: next :: rest =>
      let keep := match sibling with Some key => Nat.eqb key oldest | None => false end in
      (if keep then oldest :: rest else next :: rest) ++ [frame]
  | _ => [frame]
  end.

Theorem two_slots_keep_oldest_witnessed_sibling sibling next incoming :
  replace_full (Some sibling) [sibling; next] incoming = [sibling; incoming].
Proof. unfold replace_full. now rewrite Nat.eqb_refl. Qed.

Theorem witnessed_replacement_preserves_full_count sibling oldest rest frame :
  length (replace_full sibling (oldest :: rest) frame) = length (oldest :: rest).
Proof.
  destruct rest as [|next rest]; [reflexivity|].
  destruct sibling as [key|]; unfold replace_full;
    [destruct (Nat.eqb key oldest)|]; rewrite app_length; simpl;
    now rewrite Nat.add_1_r.
Qed.

Print Assumptions two_slots_keep_oldest_witnessed_sibling.
Print Assumptions witnessed_replacement_preserves_full_count.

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
Theorem missing_witness_fragment_refuses refs r h g root view present : In r refs ->
 present r=false -> complete_block h g root view (Some refs) present=None.
Proof. intros I M. destruct (complete_block h g root view (Some refs) present) as [xs|] eqn:E; auto.
 apply complete_block_exact in E as [[= <-] [P _]]. rewrite Forall_forall in P.
 specialize (P _ I). congruence. Qed.
(* Residency is indexed by (pool, full canonical reference). *)
Definition resident_payload (entries:list (nat*nat)) pool frame :=
 existsb (fun e => (fst e =? pool) && (snd e =? frame)) entries.
Theorem foreign_pool_cannot_supply_block refs r h g root view pool entries :
 In r refs -> ~ In (pool,r) entries ->
 complete_block h g root view (Some refs) (resident_payload entries pool)=None.
Proof. intros I M. apply (missing_witness_fragment_refuses _ r); auto.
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
(* A managed reader can ask the host for cache space only after the
   initial source check. This check is not authority for any future fetch. *)
Definition admits_device source_ready stopping :=
  andb source_ready (negb stopping).

Definition requests_host_slot source_ready stopping cache_enabled :=
  andb (admits_device source_ready stopping) cache_enabled.

Theorem host_slot_needs_ready_source source_ready stopping cache_enabled :
  requests_host_slot source_ready stopping cache_enabled = true <->
  source_ready = true /\ stopping = false /\ cache_enabled = true.
Proof. destruct source_ready, stopping, cache_enabled; simpl; intuition discriminate. Qed.

Theorem stopped_before_device_admits_nothing ready cache_enabled :
  admits_device ready true = false /\ requests_host_slot ready true cache_enabled = false.
Proof. destruct ready; reflexivity || (split; reflexivity). Qed.
Print Assumptions host_slot_needs_ready_source.
Print Assumptions stopped_before_device_admits_nothing.

Theorem single_slot_snapshots_suffice h g root view a b : publishable h g root view=true ->
 complete_block h g root view (Some [a;b]) (captured [[a];[b]])=Some [a;b].
Proof. intro P. apply complete_block_exact. split; [reflexivity|]. split; [|exact P].
 constructor; [|constructor;[|constructor]]; unfold captured; simpl;
 rewrite Nat.eqb_refl; repeat rewrite orb_true_r; reflexivity. Qed.

(* Capture consecutive hits from one cache observation. Stop at the first
   miss; after fetching it, the remaining rows need a fresh observation. *)
Fixpoint capture_prefix (resident : nat -> bool) (pending : list nat) :=
  match pending with
  | [] => ([], [])
  | n :: rest => if resident n then
      let '(hits, todo) := capture_prefix resident rest in (n :: hits, todo)
    else ([], pending)
  end.

Theorem capture_prefix_stops_at_first_miss resident pending hits todo :
  capture_prefix resident pending = (hits, todo) ->
  pending = hits ++ todo /\ Forall (fun n => resident n = true) hits /\
  (match todo with [] => True | n :: _ => resident n = false end).
Proof.
  revert hits todo. induction pending as [|n rest IH]; intros hits todo H; simpl in H.
  - inversion H; subst. repeat split; constructor.
  - destruct (resident n) eqn:E.
    + destruct (capture_prefix resident rest) as [prefix suffix] eqn:C.
      specialize (IH prefix suffix eq_refl) as [R [P S]].
      inversion H; subst. simpl. repeat split; auto using Forall_cons.
    + inversion H; subst. simpl. repeat split; auto using Forall_nil.
Qed.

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
    h refs missing resident later next_need next_resident :
 observe_pair attempts sink src cert g idx digest Sink=Some None ->
 In missing refs -> resident missing=false ->
 (exists t, In (Validated t) attempts /\ lookup t sink src cert g idx digest Sink=None) /\
 complete_block h g digest digest (Some refs) resident=None /\
 (forall staged refs, complete_block later g digest staged next_need next_resident=Some refs <->
    next_need=Some refs /\ Forall (fun n=>next_resident n=true) refs /\ publishable later g digest staged=true).
Proof. intros A M P. split.
 - exact (checked_decision_witness _ _ _ _ _ _ _ _ _ A).
 - split; [eapply missing_witness_fragment_refuses; eauto | intros; apply complete_block_exact]. Qed.

(* Losing all lookup routes is not a checked negative or a sparse hole. It
   changes neither the resident frames nor the holder's publication gate. *)
Theorem interrupted_lookup_separates_block_results n sink src cert g idx digest
    h refs missing resident warm :
 In missing refs -> resident missing=false ->
 Forall (fun r=>resident r=true) warm -> publishable h g digest digest=true ->
 observe_pair (repeat Interrupted n) sink src cert g idx digest Sink=None /\
 complete_block h g digest digest (Some refs) resident=None /\
 complete_block h g digest digest (Some warm) resident=Some warm.
Proof. intros M A R P. split.
 - induction n; simpl; auto.
 - split; [eapply missing_witness_fragment_refuses; eauto | apply complete_block_exact; auto]. Qed.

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

(* One funded table covers every slot. A fill publishes only after evictions
   leave room for the incoming verified payload; the byte charge is not a
   count of wire frames. Capture and publication authority are unchanged. *)
Definition resident_room cell table kept bytes :=
  (table <=? cell) && (bytes <=? cell - table) &&
  (kept <=? cell - table - bytes).

Theorem resident_fill_stays_within_cell cell table kept bytes :
  resident_room cell table kept bytes = true -> table + kept + bytes <= cell.
Proof.
  unfold resident_room. repeat rewrite andb_true_iff.
  intros [[T B] K]. apply Nat.leb_le in T, B, K. lia.
Qed.

Print Assumptions resident_fill_stays_within_cell.

(* Local synchronous I/O can retire the disposable extent without touching
   the ordered charge. Only the separate grant return releases that charge. *)
Definition fail_disk (local ordered terminal : bool) := (local && negb terminal, ordered).
Theorem disk_failure_preserves_ordered_credit local ordered terminal :
  snd (fail_disk local ordered terminal) = ordered.
Proof. reflexivity. Qed.
Theorem terminal_disk_failure_releases_local_credit local ordered :
  fst (fail_disk local ordered true) = false.
Proof. destruct local; reflexivity. Qed.
Theorem failed_disk_reply_still_checks_publication h g selected staged need present :
  complete_block h g selected staged need present <> None ->
  publishable h g selected staged = true.
Proof.
  destruct need as [refs|]; [|now intros []].
  unfold complete_block. destruct (publishable h g selected staged); [reflexivity|].
  now rewrite andb_false_r; intros [].
Qed.


(* Close synchronous local I/O before proposing. Consensus changes only the
   exact charged row and does not discharge the read grant or the RAM budget. *)
Definition surrender_disk local committed exact charged :=
  charged && negb (negb local && committed && exact).

Theorem disk_surrender_requires_drain_commit_and_exact_grant local committed exact :
  surrender_disk local committed exact true = false ->
  local = false /\ committed = true /\ exact = true.
Proof. unfold surrender_disk. destruct local, committed, exact; simpl; tauto || discriminate. Qed.

Theorem repeated_disk_surrender_cannot_spend_another_credit local committed exact :
  surrender_disk local committed exact false = false.
Proof. reflexivity. Qed.

(* The deployment and peer/journal domain must agree. Merely having a
   disk slot does not allow the newer command in a legacy enrollment. *)
Definition accepts_disk_surrender decoder journal wire positive_disk :=
  decoder && journal && wire && positive_disk.

Theorem disk_surrender_requires_matching_enabled_domain decoder journal wire positive_disk :
  accepts_disk_surrender decoder journal wire positive_disk = true ->
  decoder = true /\ journal = true /\ wire = true /\ positive_disk = true.
Proof. unfold accepts_disk_surrender. repeat rewrite andb_true_iff. tauto. Qed.

Print Assumptions disk_surrender_requires_matching_enabled_domain.
