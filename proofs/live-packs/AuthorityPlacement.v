(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Strings.String NArith Lia.
Require Import SlotReuse.
Import ListNotations.
(* A frame identity includes its canonical key, digest and length. The pack
   driver supplies durable only after fs-verity, inode + name barriers and a
   full readback. This model does not prove the host filesystem's barriers. *)
Inductive requirement := Current | LocalRow | Durable | Room.
Definition checks := [Current;LocalRow;Durable;Room].
Definition allowed cut local durable room := forallb (fun c=>match c with
 | Current=>cut | LocalRow=>local | Durable=>durable | Room=>room end) checks.
Lemma publication_exact c l d r : allowed c l d r=true <-> c=true /\ l=true /\ d=true /\ r=true.
Proof. unfold allowed,checks;simpl;rewrite andb_true_r,!andb_true_iff;tauto. Qed.

(* Snapshot references survive predecessor rotation. Rank unpinned local
   rows first for recycle, but leave reuse to the retained-root scanner.
   "pinned" resolves the exact placement in the admitted snapshot maps. *)
Definition source_rank pinned (offset:nat) := (negb pinned,offset).
Definition higher a b := (fst a && negb (fst b)) ||
                         (Bool.eqb (fst a) (fst b) && Nat.ltb (snd b) (snd a)).
Theorem unpinned_source_first free pinned :
  higher (source_rank false free) (source_rank true pinned)=true.
Proof. reflexivity. Qed.
Theorem equal_pins_prefer_higher_offset pin a b :
  higher (source_rank pin a) (source_rank pin b)=Nat.ltb b a.
Proof. destruct pin; reflexivity. Qed.
Print Assumptions unpinned_source_first.
Print Assumptions equal_pins_prefer_higher_offset.

Inductive location := Member (slot:nat) | External.
Definition row := (nat*location)%type.
Definition publish (r:row) cut durable room := if allowed cut
 (match snd r with Member _=>true|External=>false end) durable room
 then Some (fst r,External) else None.
Theorem publish_exact k s c d m out : publish (k,Member s) c d m=Some out ->
 c=true /\ d=true /\ m=true /\ out=(k,External).
Proof. unfold publish;simpl snd;simpl fst;destruct (allowed c true d m) eqn:E;try discriminate.
 apply publication_exact in E;intro H;inversion H;tauto. Qed.
Definition read (member:nat->option nat) (pack:option nat) (r:row) :=
 let expected:=fst r in match (match snd r with Member s=>member s|External=>pack end) with
 | Some k=>if Nat.eqb k expected then Some k else None | None=>None end.
Theorem cold_after_reuse k member other : read member (Some k) (k,External)=Some k /\
 read member None (k,External)=None /\ (other<>k->read member (Some other) (k,External)=None).
Proof. unfold read;simpl;rewrite Nat.eqb_refl;repeat split;intro N;apply Nat.eqb_neq in N;now rewrite N. Qed.
Definition uses s (r:row) := match snd r with Member p=>Nat.eqb s p|External=>false end.
Definition marked retained pins p s := match p with SlotReuse.Retained=>existsb (uses s) retained
 | SlotReuse.Detached=>existsb (Nat.eqb s) pins end.
Theorem predecessor_or_snapshot_protects retained pins k s start count budget :
 In (k,Member s) retained -> ~In s (batch (marked retained pins) start count budget).
Proof. intros H G;apply granted_slot in G as [_ N];specialize (N Retained);unfold marked in N.
 assert (E:existsb (uses s) retained=true) by (apply existsb_exists;exists (k,Member s);split;[exact H|simpl;apply Nat.eqb_refl]). congruence. Qed.
Local Open Scope string_scope.
Definition name c:=match c with Current=>"same_cut"|LocalRow=>"member_row"|Durable=>"durable"|Room=>"metadata_room" end.
Set Printing Width 1000000.
Redirect "authority_source_rank" Eval vm_compute in "(!pinned, r.offset)".
Redirect "authority_publish" Eval vm_compute in (concat " && " (map name checks)).

(* Retirement operates only on the writer's newly minted inode.  The scan
   contains both retained catalogs, including their captured volume maps.
   Replacing a directory name can never change a Member read.  No external
   read may survive this cut, even if it is only in the predecessor. *)
Inductive retire_req := Session | SameMember | ExactInode | Unmarked.
Definition retire_checks := [Session; SameMember; ExactInode; Unmarked].
Definition retire_ok session member exact unmarked := forallb (fun req =>
  match req with Session=>session | SameMember=>member | ExactInode=>exact
               | Unmarked=>unmarked end) retire_checks.
Definition external (r:row) := match snd r with External=>true | Member _=>false end.
Definition is_clear (stamp cut:nat) (retained:list row) :=
  Nat.eqb stamp cut && negb (existsb external retained).
Theorem retire_exact s m e stamp cut rows :
  retire_ok s m e (is_clear stamp cut rows)=true ->
  s=true /\ m=true /\ e=true /\ stamp=cut /\
  forall r, In r rows -> external r=false.
Proof.
  unfold retire_ok,retire_checks,is_clear;simpl;rewrite andb_true_r,!andb_true_iff,
    Nat.eqb_eq,negb_true_iff. intros [S [M [E [C N]]]]; repeat split;auto.
  intros r I;destruct (external r) eqn:X;auto.
  assert (existsb external rows=true) by (apply existsb_exists;exists r;auto). congruence.
Qed.
Theorem unlink_or_replace_preserves_every_retained_read s m e stamp cut rows member before after r :
  retire_ok s m e (is_clear stamp cut rows)=true -> In r rows ->
  read member before r=read member after r.
Proof. intros H I. apply retire_exact in H as [_ [_ [_ [_ All]]]].
  specialize (All _ I);destruct r as [k [slot|]];[reflexivity|discriminate]. Qed.
Example predecessor_prevents_retirement :
  retire_ok true true true (is_clear 2 2 [(1,Member 9);(0,External)])=false.
Proof. reflexivity. Qed.
Example replacing_after_last_predecessor_rotates :
  retire_ok true true true (is_clear 3 3 [(2,Member 7);(1,Member 9)])=true /\
  read (fun _=>None) (Some 2) (2,External)=Some 2.
Proof. split; reflexivity. Qed.
Definition retire_name c:=match c with Session=>"session"|SameMember=>"same_member"
  |ExactInode=>"exact"|Unmarked=>"unmarked" end.
Redirect "authority_unlink" Eval vm_compute in (concat " && " (map retire_name retire_checks)).
(* Before the link, ext4 may lose the anonymous inode altogether. For the
   namespace all that matters is whether the initialized bytes were stable at
   the first possible link. A failed operation may have taken effect: stopping
   on either side of any step covers lost completions as well as clean cuts. *)
Module Preparation.
Inductive op := Reserve | Body | Header | Sync | Link.
Definition member_schedule := [Body; Header; Sync; Link].
Definition auxiliary_schedule := Reserve :: member_schedule.
Record state := st { body:bool; header:bool; stable:bool; named:option bool }.
Definition step s op := match op with
 | Reserve => s
 | Body => st true (header s) false (named s)
 | Header => st (body s) true false (named s)
 | Sync => st (body s) (header s) (body s && header s) (named s)
 | Link => st (body s) (header s) (stable s)
               (match named s with None => Some (stable s) | occupied => occupied end)
 end.
Definition cut initial n := fold_left step (firstn n auxiliary_schedule) (st false false false initial).
Theorem no_partial_name n : named (cut None n)=None \/ named (cut None n)=Some true.
Proof. destruct n as [|[|[|[|[|[|n]]]]]];cbn;auto. Qed.
Theorem no_replacement valid n : named (cut (Some valid) n)=Some valid.
Proof. destruct n as [|[|[|[|[|[|n]]]]]];reflexivity. Qed.
(* Body, header and sync failures can drop the unnamed attempt without
   acquiring a name or changing a preexisting name. The next attempt
   starts from an empty inode, regardless of partial completion. *)
Theorem failed_before_link_preserves_name initial n : n <= 4 ->
  named (cut initial n) = initial.
Proof. destruct n as [|[|[|[|[|n]]]]]; try reflexivity; lia. Qed.
Print Assumptions failed_before_link_preserves_name.

(* Strict failure executes only the reservation prefix, whether the kernel
   allocated none or part of the range before returning an error. *)
Theorem failed_reservation_never_writes_or_links initial :
  cut initial 1 = st false false false initial.
Proof. reflexivity. Qed.
Print Assumptions failed_reservation_never_writes_or_links.

Theorem all_steps_expose_stable : named (cut None 5)=Some true.
Proof. reflexivity. Qed.
Definition spelling op := match op with Reserve=>"Part::Reserve"|Body=>"Part::Body"|Header=>"Part::Header"
 | Sync=>"Part::Sync"|Link=>"Part::Link" end.
Definition spell_schedule schedule :=
 (String.append "[" (String.append (concat ", " (map spelling schedule)) "]")).
Redirect "pack_prepare_order" Eval vm_compute in
 (spell_schedule member_schedule).
Redirect "auxiliary_prepare_order" Eval vm_compute in
 (spell_schedule auxiliary_schedule).
End Preparation.
(* Rust's unlinked bit is set only by a successful unlink under the
   exact-inode guard. The open inode and exclusive directory custody remain
   across retry. The next job must also use the current retained marks. *)
Inductive retirement_phase := NamedEntry | PendingDirectorySync | FreeEntry.
Definition resume_unlink phase session member absent unlinked_inode unmarked synced :=
  match phase with
  | PendingDirectorySync =>
      if retire_ok session member (absent && unlinked_inode) unmarked && synced
      then FreeEntry else PendingDirectorySync
  | other => other
  end.

Theorem complete_pending_unlink session member absent unlinked_inode unmarked synced :
  resume_unlink PendingDirectorySync session member absent unlinked_inode unmarked synced = FreeEntry ->
  session=true /\ member=true /\ absent=true /\ unlinked_inode=true /\ unmarked=true /\ synced=true.
Proof.
  destruct session, member, absent, unlinked_inode, unmarked, synced;
    cbn [resume_unlink retire_ok retire_checks forallb andb]; intuition discriminate.
Qed.

Theorem pending_retry_does_not_restore_named_entry session member absent unlinked_inode unmarked synced :
  resume_unlink PendingDirectorySync session member absent unlinked_inode unmarked synced <> NamedEntry.
Proof. unfold resume_unlink; destruct (_ && synced); discriminate. Qed.

Print Assumptions complete_pending_unlink.
Print Assumptions pending_retry_does_not_restore_named_entry.

(* A successful link confers custody of the held create-time inode before
   any name readback. This is not permission to publish or unlink. A failed
   or unreadable link cannot establish custody; inherited stages never do. *)
Definition failed_preparation_custody own_link pinned exact verified synced promotion :=
  own_link && pinned && negb (exact && verified && synced && promotion).

Theorem failed_stage_identity_keeps_original_custody verified synced promotion :
  failed_preparation_custody true true false verified synced promotion = true.
Proof. reflexivity. Qed.

Theorem failed_prepare_sync_keeps_exact_own_custody promotion :
  failed_preparation_custody true true true true false promotion = true.
Proof. reflexivity. Qed.

Theorem failed_preparation_has_no_inherited_custody pinned exact verified synced promotion :
  failed_preparation_custody false pinned exact verified synced promotion = false.
Proof. reflexivity. Qed.

Print Assumptions failed_stage_identity_keeps_original_custody.
Print Assumptions failed_prepare_sync_keeps_exact_own_custody.
Print Assumptions failed_preparation_has_no_inherited_custody.

(* The create descriptor's proc link opens the same inode read-only. This
   kernel identity assumption does not extend to an arbitrary stage name.
   The caller keeps that read-only pin even if its first named check fails. *)
Definition stage_link_custody opened_readonly linked :=
  if andb opened_readonly linked then Some false else None.

Theorem no_writable_pin_after_stage_link opened_readonly linked writable :
  stage_link_custody opened_readonly linked = Some writable ->
  opened_readonly = true /\ linked = true /\ writable = false.
Proof. destruct opened_readonly, linked; cbn; intuition congruence. Qed.

Theorem stage_reopen_failure_gives_no_custody linked :
  stage_link_custody false linked = None.
Proof. reflexivity. Qed.

Print Assumptions no_writable_pin_after_stage_link.
Print Assumptions stage_reopen_failure_gives_no_custody.

(* The same cut can be retried with another group. The create-time header
   commits to its ordered complete body under the existing digest assumption.
   A new group bypasses reuse, not the existing custody or reachability checks. *)
Definition stage_obsolete same_cut same_header unlinked :=
  negb same_cut || negb same_header || unlinked.

Theorem same_cut_new_group_is_obsolete unlinked :
  stage_obsolete true false unlinked = true.
Proof. reflexivity. Qed.

Theorem unchanged_linked_stage_is_retryable :
  stage_obsolete true true false = false.
Proof. reflexivity. Qed.

Inductive stage_fact := NewCut | NewHeader | PendingUnlink.
Definition stage_checks := [NewCut; NewHeader; PendingUnlink].
Definition stage_fact_name c :=
  match c with NewCut => "!same_cut" | NewHeader => "!same_header" | PendingUnlink => "unlinked" end.
Redirect "authority_stage_obsolete" Eval vm_compute in (concat " || " (map stage_fact_name stage_checks)).

(* The ordered search may pass a vacant ordinal obstructed by a different
   inherited stage. A completed match of metadata, header and payload is
   only eligibility for full sealing; no cleanup or publication authority. *)
Inductive stage_candidate_fact := OwnStage | AbsentStage | ExactStage.
Definition stage_candidate_checks := [OwnStage; AbsentStage; ExactStage].
Definition stage_candidate owned absent exact_stage := existsb (fun c =>
  match c with OwnStage => owned | AbsentStage => absent | ExactStage => exact_stage end)
  stage_candidate_checks.
Definition stage_candidate_name c :=
  match c with OwnStage => "owned" | AbsentStage => "absent" | ExactStage => "exact_stage" end.
Redirect "authority_stage_candidate" Eval vm_compute in (concat " || " (map stage_candidate_name stage_candidate_checks)).

Definition stage_matches exact_meta exact_header exact_body :=
  exact_meta && exact_header && exact_body.

Theorem next_vacancy_after_inherited_mismatch A (blocked next : A) rest meta header :
  find snd ((blocked, stage_candidate false false (stage_matches meta header false)) ::
            (next, stage_candidate false true false) :: rest) = Some (next, true).
Proof. destruct meta, header; reflexivity. Qed.

Theorem inherited_stage_needs_exact_bytes meta header body :
  stage_candidate false false (stage_matches meta header body) = true ->
  meta = true /\ header = true /\ body = true.
Proof. destruct meta, header, body; cbn; intuition congruence. Qed.

Theorem matching_inherited_stage_is_eligible : stage_candidate false false true = true.
Proof. reflexivity. Qed.

(* A mismatched stage contributes no vacant candidate. Only an explicit
   recycle of a session-owned, unmarked entry can proceed past it. Exact
   identity and durable retirement remain separate, mandatory checks. *)
Definition recycle_candidate recycle unmarked may_retire := recycle && unmarked && may_retire.
Redirect "authority_recycle_candidate" Eval vm_compute in ("recycle && clear && may_retire"%string).
Definition choose_slot {A} (matching vacant recycled : option A) :=
  match matching with Some _ => matching | None =>
    match vacant with Some _ => vacant | None => recycled end
  end.

Theorem obstructed_stage_does_not_hide_recyclable_slot A (blocked slot : A) meta header :
  let vacant := if stage_candidate false false (stage_matches meta header false)
                then Some blocked else None in
  let recycled := if recycle_candidate true true true then Some slot else None in
  choose_slot None vacant recycled = Some slot.
Proof. destruct meta, header; reflexivity. Qed.

Theorem recycle_candidate_requires_all recycle unmarked may_retire :
  recycle_candidate recycle unmarked may_retire = true ->
  recycle = true /\ unmarked = true /\ may_retire = true.
Proof. unfold recycle_candidate; rewrite !andb_true_iff; intuition. Qed.

Theorem reuse_prefers_matching_then_vacant A (slot : A) vacant recycled :
  choose_slot (Some slot) vacant recycled = Some slot /\
  choose_slot None (Some slot) recycled = Some slot.
Proof. split; reflexivity. Qed.

(* Only explicit recycle can visit one occupied candidate after an
   anonymous allocation refusal. An unknown/linked outcome never qualifies.
   Nomination does not grant unlink; the same marks and custody still apply. *)
Definition capacity_retry replacing recycle anonymous_capacity :=
  negb replacing && recycle && anonymous_capacity.

Theorem capacity_retry_does_not_repeat recycle anonymous_capacity :
  capacity_retry true recycle anonymous_capacity = false.
Proof. reflexivity. Qed.

Theorem capacity_retry_keeps_retirement_checks replacing recycle anonymous_capacity
  clear may_retire member exact :
  capacity_retry replacing recycle anonymous_capacity = true ->
  recycle_candidate recycle clear may_retire = true ->
  retire_ok may_retire member exact clear = true ->
  replacing = false /\ recycle = true /\ anonymous_capacity = true /\
  clear = true /\ may_retire = true /\ member = true /\ exact = true.
Proof.
  unfold capacity_retry, recycle_candidate, retire_ok, retire_checks; simpl.
  repeat rewrite andb_true_iff; rewrite negb_true_iff; intuition.
Qed.

Print Assumptions capacity_retry_does_not_repeat.
Print Assumptions capacity_retry_keeps_retirement_checks.
Redirect "authority_capacity_retry" Eval vm_compute in "!replacing && recycle && anonymous_capacity".

(* An empty result from placement (not a storage error) permits one
   reselection in the bank. This takes only the existing-entry route: exact
   inode custody, barriers and verification are still required by publish. *)
Definition match_fallback bank no_destination existing_only :=
  bank && no_destination && negb existing_only.

Theorem no_second_fallback bank empty : match_fallback bank empty true = false.
Proof. destruct bank, empty; reflexivity. Qed.

Theorem fallback_only_after_no_destination bank empty prior :
  match_fallback bank empty prior = true -> bank = true /\ empty = true /\ prior = false.
Proof. destruct bank, empty, prior; simpl; intuition discriminate. Qed.

Print Assumptions no_second_fallback.
Print Assumptions fallback_only_after_no_destination.
Redirect "authority_match_fallback" Eval vm_compute in "bank && no_destination && !existing_only".

(* The owner filters each occupied slot by custody and marks, then probes
   that slot's stage. Incompatible stages skip the slot; observation errors
   abort before mutating anything. A positive probe only nominates a slot:
   the existing exact-inode unlink and sealed prepare checks still apply.
   This assumes the held directory's exclusive custody and truthful reads. *)
Definition recycle_ready recycle unmarked may_retire owned absent exact_stage :=
  recycle_candidate recycle unmarked may_retire && stage_candidate owned absent exact_stage.

Theorem obstructed_destination_never_nominated recycle unmarked may_retire :
  recycle_ready recycle unmarked may_retire false false false = false.
Proof. unfold recycle_ready, stage_candidate; apply andb_false_r. Qed.

Theorem admitted_recycle_keeps_custody_and_stage_checks recycle unmarked may_retire owned absent exact_stage :
  recycle_ready recycle unmarked may_retire owned absent exact_stage = true ->
  recycle = true /\ unmarked = true /\ may_retire = true /\
  (owned = true \/ absent = true \/ exact_stage = true).
Proof.
  unfold recycle_ready; rewrite andb_true_iff.
  intros [R S]; apply recycle_candidate_requires_all in R.
  destruct owned, absent, exact_stage; cbn in S; intuition discriminate.
Qed.

Print Assumptions obstructed_stage_does_not_hide_recyclable_slot.
Print Assumptions recycle_candidate_requires_all.
Print Assumptions obstructed_destination_never_nominated.
Print Assumptions admitted_recycle_keeps_custody_and_stage_checks.

(* A stage is not a placement. Failed promotion or preparation retains
   cleanup custody only for an inode created by
   this writer. The stage and final names are
   disjoint under exclusive custody; the current retained walk must still
   show the destination slot is unused. *)
Definition clear_stage owned stale_or_pending local unmarked destination_absent exact synced :=
  owned && stale_or_pending && local && unmarked && destination_absent && exact && synced.

Theorem no_inherited_or_substituted_stage_cleanup owned stale_or_pending local
    unmarked destination_absent exact synced :
  clear_stage owned stale_or_pending local unmarked destination_absent exact synced = true ->
  owned = true /\ exact = true /\ local = true /\ unmarked = true /\
  destination_absent = true /\ synced = true.
Proof. unfold clear_stage; rewrite !andb_true_iff; tauto. Qed.

Theorem failed_stage_sync_retains_custody owned stale_or_pending local unmarked destination_absent exact :
  clear_stage owned stale_or_pending local unmarked destination_absent exact false = false.
Proof. unfold clear_stage; apply andb_false_r. Qed.

Theorem new_group_cannot_clear_a_marked_slot owned same_cut same_header unlinked local absent exact synced :
  clear_stage owned (stage_obsolete same_cut same_header unlinked) local false absent exact synced = false.
Proof. unfold clear_stage. destruct (_ && _ && local); reflexivity. Qed.

Print Assumptions next_vacancy_after_inherited_mismatch.
Print Assumptions matching_inherited_stage_is_eligible.
Print Assumptions inherited_stage_needs_exact_bytes.
Print Assumptions same_cut_new_group_is_obsolete.
Print Assumptions unchanged_linked_stage_is_retryable.
Print Assumptions new_group_cannot_clear_a_marked_slot.
Print Assumptions no_inherited_or_substituted_stage_cleanup.
Print Assumptions failed_stage_sync_retains_custody.

(* v5: both labels bound all slot ordinals below 16. The retained-graph walk
   visits every external edge (including snapshots and retained descriptors)
   before giving its u16 to the current-cut owner. The fold is insensitive to
   ordering/duplicates. Only an observed current cut, never a missing mark,
   can prove the absence required by the existing exact-inode unlink guard. *)
Module Bank.
Fixpoint mark (slots:list N) : N := match slots with
 | [] => 0%N | s::rest => N.setbit (mark rest) s end.
Lemma mark_exact slots i : N.testbit (mark slots) i=true <-> In i slots.
Proof. induction slots as [|s rest IH]; cbn [mark In].
 - rewrite N.bits_0. split; [discriminate|contradiction].
 - destruct (N.eq_dec s i) as [->|D].
   + rewrite N.setbit_eq. tauto.
   + rewrite N.setbit_neq by exact D. rewrite IH. tauto.
Qed.
Definition free (m:option N) i := match m with
 | Some b => negb (N.testbit b i) | None => false end.
Theorem free_exact slots i : free (Some (mark slots)) i=true <-> ~In i slots.
Proof. cbn [free]. rewrite negb_true_iff, <- mark_exact.
 destruct (N.testbit _ _); intuition discriminate. Qed.
Theorem retirement_preserves_pins A (pack:N->A) (new:A) slots victim :
 free (Some (mark slots)) victim=true -> forall i, In i slots ->
 (if N.eq_dec victim i then new else pack i)=pack i.
Proof. rewrite free_exact. intros F i H; destruct (N.eq_dec victim i) as [->|]; tauto. Qed.
(* Rust's shift is in range because ordinal < label slot count <= 16. *)
Inductive op := Mark | Unmarked.
Definition emit o := match o with
 | Mark => "bits | (1u16 << slot)"
 | Unmarked => "marks.is_some_and(|bits| bits & (1u16 << slot) == 0)" end.
Redirect "authority_mark" Eval vm_compute in (emit Mark).
Redirect "authority_unmarked" Eval vm_compute in (emit Unmarked).
(* The table is built by hashing the complete pinned body and each page.
   The map supplies the expected identity; index is the first matching page
   in physical order (pack_header::page). Collision resistance and fs-verity
   are assumptions, not facts about untrusted header fields. *)
Fixpoint page (body:list N) (key:N) : option nat := match body with
 | [] => None | d::rest => if N.eqb d key then Some 0 else option_map S (page rest key) end.
Lemma page_sound body key n : page body key=Some n -> nth_error body n=Some key.
Proof. revert n;induction body as [|d rest IH];simpl;intros n E;try discriminate.
 destruct (N.eqb d key) eqn:B.
 - apply N.eqb_eq in B;inversion E;subst;reflexivity.
 - destruct (page rest key) eqn:P;simpl in E;try discriminate. inversion E;subst;simpl. apply IH;reflexivity. Qed.
Lemma page_exists body key : In key body -> exists n, page body key=Some n.
Proof. induction body as [|d rest IH];simpl;intros H;[contradiction|].
 destruct (N.eqb d key) eqn:B;[exists 0;reflexivity|]. apply N.eqb_neq in B;destruct H as [E|H];[contradiction|].
 destruct (IH H) as [n P];rewrite P;exists (S n);reflexivity. Qed.
Definition binds_all (pack:N->list N) (edges:list (N*N)) :=
 forall s k, In (s,k) edges -> In k (pack s).
Theorem cold_after_slot_change pack edges slot replacement : binds_all pack edges ->
 (binds_all (fun i=>if N.eq_dec slot i then replacement else pack i) edges <->
  forall k, In (slot,k) edges -> In k replacement).
Proof. intros before;split.
 - intros after k edge;specialize (after slot k edge);cbv beta in after.
   destruct (N.eq_dec slot slot);[exact after|contradiction].
 - intros matching i k edge;destruct (N.eq_dec slot i) as [->|D];auto. Qed.
(* A missing page can invalidate a retained root even if another page in that
   same inode still verifies. In particular snapshot-only edges pin the slot. *)
Example one_page_not_both : ~binds_all (fun _=>[1%N]) [(0%N,1%N);(0%N,2%N)].
Proof. intro H;specialize (H 0%N 2%N);simpl in H;intuition discriminate. Qed.
Theorem replace_crash_closure table edges slot : binds_all table edges ->
 free (Some (mark (map fst edges))) slot=true -> forall disk_after:list N,
 binds_all (fun i=>if N.eq_dec slot i then disk_after else table i) edges.
Proof. intros before F after i k edge;destruct (N.eq_dec slot i) as [->|D];simpl.
 - rewrite free_exact in F. exfalso;apply F,in_map_iff. exists (i,k);auto.
 - exact (before i k edge). Qed.
(* Iterator::position implements the same first-match recursion as [page].
   The proof assumes collision resistance, sealed inode custody, and the full
   canonical key/payload verification at the selected physical offset. *)
Redirect "authority_page" Eval vm_compute in "digests.position(|d| d == expected)".
Definition retire_only clear owned := clear && owned.
Redirect "authority_retire_only" Eval vm_compute in "clear && owned".
Theorem retire_only_preserves_every_retained_edge table edges slot owned :
  binds_all table edges -> retire_only (free (Some (mark (map fst edges))) slot) owned=true ->
  binds_all (fun i=>if N.eq_dec slot i then [] else table i) edges.
Proof.
  intros before allowed. apply andb_true_iff in allowed as [clear _].
  now apply replace_crash_closure.
Qed.
Print Assumptions retire_only_preserves_every_retained_edge.
End Bank.

(* Coalesce copies every selected live row to a newly sealed bank slot.
   The same owner stages and selects one complete new map. A predecessor or
   snapshot uses its own unchanged map. Reuse is a separate retained walk. *)
Module Coalesce.
Definition admitted cut external durable room := cut && external && durable && room.
Redirect "authority_coalesce" Eval vm_compute in "same_cut && external_sources && durable && metadata_room".
Definition relocate (dest:nat) (rows:list (nat*nat)) := map (fun r => (fst r, dest)) rows.
Definition select cut external durable room dest rows :=
  if admitted cut external durable room then relocate dest rows else rows.
Theorem publish_requires_exact_guard c e d m :
  admitted c e d m=true -> c=true /\ e=true /\ d=true /\ m=true.
Proof. unfold admitted; rewrite !andb_true_iff; tauto. Qed.
Theorem no_partial_selection c e d m dest rows :
  select c e d m dest rows=rows \/ select c e d m dest rows=relocate dest rows.
Proof. unfold select; destruct (admitted c e d m); auto. Qed.
Theorem logical_rows_unchanged c e d m dest rows :
  map fst (select c e d m dest rows)=map fst rows.
Proof. unfold select; destruct (admitted c e d m); auto. induction rows; simpl; congruence. Qed.
Definition holds (contents:nat->nat->bool) (r:nat*nat) := contents (snd r) (fst r)=true.
Theorem verified_destination_supplies_every_row contents rows dest :
  (forall value src, In (value,src) rows -> contents dest value=true) ->
  forall r, In r (relocate dest rows) -> holds contents r.
Proof. intros H r I. apply in_map_iff in I as [[v s] [<- F]]. now apply (H v s). Qed.
Theorem still_selected_pack_not_retired old (rows:list (nat*nat)) :
  (exists v, In (v,old) rows) -> existsb (fun r => Nat.eqb (snd r) old) rows=true.
Proof. intros [v H]. apply existsb_exists. exists (v,old); split; auto. apply Nat.eqb_refl. Qed.
Print Assumptions publish_requires_exact_guard.
Print Assumptions no_partial_selection.
Print Assumptions logical_rows_unchanged.
Print Assumptions verified_destination_supplies_every_row.
Print Assumptions still_selected_pack_not_retired.
(* A retry nominates only an unselected inode under the same writer's
   custody and with the exact ordered frame digest vector. It must still
   pass name, barrier and full frame verification before it can count as
   durable. The retained graph also marks the two selected source slots. *)
Definition retry clear owned exact_pages := clear && owned && exact_pages.
Redirect "authority_coalesce_retry" Eval vm_compute in "clear && owned && exact_pages".
Definition confirmed_retry clear owned exact_pages name_current synced all_frames :=
  retry clear owned exact_pages && name_current && synced && all_frames.
Theorem retry_requires_whole_group clear owned pages named synced verified :
  confirmed_retry clear owned pages named synced verified=true ->
  clear=true /\ owned=true /\ pages=true /\ named=true /\ synced=true /\ verified=true.
Proof. unfold confirmed_retry,retry. rewrite !andb_true_iff. tauto. Qed.
Print Assumptions retry_requires_whole_group.
End Coalesce.
