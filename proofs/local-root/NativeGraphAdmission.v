(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List Strings.String Lia.
Import ListNotations.

(* Media walks refine the listed checks within each retained root. This rule
   does not choose the root, provide backing-file custody or prove I/O. *)
Section Admission.
Context {Root Digest Dataset:Type}.
Variable digest : Root -> Digest.
Variable equal : Digest -> Digest -> bool.
Hypothesis equal_exact : forall a b, equal a b = true <-> a = b.
Variable graph : Root -> bool.
Variable present : Root -> Dataset -> bool.

Definition admit roots expected selected :=
  match hd_error (rev roots) with
  | None => false
  | Some tip => forallb graph roots && equal (digest tip) expected && present tip selected
  end.

Theorem native_graph_exact roots expected selected :
  admit roots expected selected = true <->
  exists tip, hd_error (rev roots) = Some tip /\
    (forall r, In r roots -> graph r = true) /\
    digest tip = expected /\ present tip selected = true.
Proof.
  unfold admit. destruct (hd_error (rev roots)) as [t|].
  - rewrite !andb_true_iff, forallb_forall, equal_exact; split.
    + intros [[A B] C]. exists t; auto.
    + intros (r & [= <-] & A & B & C); auto.
  - split; [discriminate|intros (? & ? & _); discriminate].
Qed.

Theorem any_retained_failure_refuses roots expected selected r :
  In r roots -> graph r = false -> admit roots expected selected = false.
Proof.
  intros I G. destruct (admit roots expected selected) eqn:E; auto.
  apply native_graph_exact in E as (? & _ & S & _). rewrite (S r I) in G. discriminate.
Qed.
End Admission.

(* The launcher is a projection into the kernel request, not a second
   authority to recover a root, choose a source, or fall back to another mount. *)
Section Launcher.
Context {Path Identity Digest Dataset : Type}.
Record Target := {
  source : Path;
  identity : Identity;
  dataset : Dataset;
  expected_tip : Digest;
}.
Variable kernel_mount_ro : Target -> bool.
Definition direct_mount (parsed : option Target) :=
  match parsed with None => false | Some target => kernel_mount_ro target end.

Theorem direct_mount_exact parsed :
  direct_mount parsed = true <->
    exists target, parsed = Some target /\ kernel_mount_ro target = true.
Proof.
  destruct parsed as [target|]; simpl.
  - split; [intros H; now exists target|now intros (? & [= <-] & H)].
  - split; [discriminate|intros (? & H & _); discriminate].
Qed.

Theorem direct_mount_refusal_stays_refused target :
  kernel_mount_ro target = false -> direct_mount (Some target) = false.
Proof. exact (fun H => H). Qed.
End Launcher.

(* Restricted clean writable handoff. The lower port supplies exclusive
   custody and synchronous I/O; refusing the dirty suffix must never spend
   or zero an abandoned slot. Read-only recovery is not this predicate. *)
Definition clean_takeover_with {B} (both : B -> B -> B)
  (held mirrored zero_suffix room : B) :=
  both (both held mirrored) (both zero_suffix room).
Definition clean_takeover := @clean_takeover_with bool andb.

Theorem native_clean_takeover_exact held mirrored zero_suffix room :
  clean_takeover held mirrored zero_suffix room = true <->
    held = true /\ mirrored = true /\ zero_suffix = true /\ room = true.
Proof. unfold clean_takeover, clean_takeover_with. rewrite !andb_true_iff. tauto. Qed.

Theorem native_dirty_suffix_has_no_grant held mirrored room :
  clean_takeover held mirrored false room = false.
Proof. unfold clean_takeover, clean_takeover_with; now rewrite andb_false_r. Qed.

(* Do not return an owner if either copy was uncertain or if the final
   independent observation does not match the previous and new pairs. *)
Definition native_open {A} (backup primary final : bool) (owner : A) :=
  if backup && primary && final then Some owner else None.
Theorem native_open_exact {A} backup primary final (owner : A) :
  native_open backup primary final owner = Some owner <->
    backup = true /\ primary = true /\ final = true.
Proof. unfold native_open. destruct backup, primary, final; simpl; intuition congruence. Qed.

Local Open Scope string_scope.
Definition clean_takeover_code := clean_takeover_with
  (fun a b => a ++ " && " ++ b)
  "held" "mirrored" "zero_suffix" "room".
Redirect "native-clean-takeover" Eval vm_compute in clean_takeover_code.

(* Stable-on-every-write, even without FUA: failures may have spent suffix
   slots and must poison the in-memory writer. A later sync cannot forgive
   an uncertain publication, whether or not recovery sees the new root. *)
Definition writer_uses_with {B} (both:B->B->B) (success live:B) := both success live.
Definition may_use := @writer_uses_with bool andb.
Theorem native_fenced_cannot_ack success : may_use success false = false.
Proof. unfold may_use,writer_uses_with; apply andb_false_r. Qed.
Theorem native_ack_exact success live : may_use success live = true <-> success=true /\ live=true.
Proof. apply andb_true_iff. Qed.
Definition write_receipt staged dependencies backup primary checked :=
  staged && dependencies && backup && primary && checked.
Theorem native_write_receipt_exact staged dependencies backup primary checked :
  write_receipt staged dependencies backup primary checked = true <->
    staged=true /\ dependencies=true /\ backup=true /\ primary=true /\ checked=true.
Proof. unfold write_receipt. rewrite !andb_true_iff. tauto. Qed.

(* The owner lock excludes dirty or in-flight edits: admission synced the
   exact prior graph and an edit stays fenced until its complete receipt.
   The adapter still observes lower writeback errors; no new writeback is
   needed to acknowledge the already-confirmed selected prefix. *)
Definition native_namespace_sync_with {B} (both : B -> B -> B)
    (held live lower_clean : B) := both (both held live) lower_clean.
Definition native_namespace_sync := @native_namespace_sync_with bool andb.

Theorem native_namespace_sync_exact held live lower_clean :
  native_namespace_sync held live lower_clean = true <->
    held = true /\ live = true /\ lower_clean = true.
Proof. unfold native_namespace_sync, native_namespace_sync_with.
  rewrite !andb_true_iff; tauto. Qed.

Definition native_namespace_sync_code := native_namespace_sync_with
  (fun a b => a ++ " && " ++ b) "held" "live" "lower_clean".
Redirect "native-namespace-sync" Eval vm_compute in native_namespace_sync_code.

(* The selected filesystem is a projection of the retained catalog. It does
   not narrow the set of checked trees, including unselected volume maps. *)
Section MixedCatalog.
Context {Root Dataset : Type}.
Variable catalog : Root -> list Dataset.
Variable checked_tree : Root -> Dataset -> bool.
Definition mixed_root_valid r := forallb (checked_tree r) (catalog r).
Definition mixed_catalog_valid roots := forallb mixed_root_valid roots.

Theorem native_mixed_catalog_exact roots :
  mixed_catalog_valid roots = true <->
    forall r d, In r roots -> In d (catalog r) -> checked_tree r d = true.
Proof.
  unfold mixed_catalog_valid, mixed_root_valid. rewrite forallb_forall.
  split.
  - intros H r d R D. specialize (H r R). rewrite forallb_forall in H. exact (H d D).
  - intros H r R. apply forallb_forall. intros d D. now apply H.
Qed.

Theorem native_mixed_bad_neighbor_refuses roots r d :
  In r roots -> In d (catalog r) -> checked_tree r d = false ->
  mixed_catalog_valid roots = false.
Proof.
  intros R D B. destruct (mixed_catalog_valid roots) eqn:E; auto.
  pose proof ((proj1 (native_mixed_catalog_exact roots) E) r d R D). congruence.
Qed.
End MixedCatalog.

(* The adapter starts this one-shot job only after opening the lower member
   in the calling task. The scheduler primitive must join completion before
   the job storage or caller-owned references can be reclaimed. *)
Definition joined_native_open {A} (custody joined : bool) (result : option A) :=
  if custody && joined then result else None.

Theorem native_worker_returns_only_confirmed {A} custody joined backup primary final (owner : A) :
  joined_native_open custody joined (native_open backup primary final owner) = Some owner <->
    custody = true /\ joined = true /\ backup = true /\ primary = true /\ final = true.
Proof.
  unfold joined_native_open. destruct (custody && joined) eqn:E.
  - apply andb_true_iff in E. rewrite native_open_exact. tauto.
  - split; [discriminate|intros (C & J & _); now rewrite C,J in E].
Qed.

(* Ordinary admission retains the member on the caller, lending it to the
   worker for verification only. Registration sees a result only after the join. *)
Theorem ordinary_worker_returns_only_checked {A} custody joined (checked : option A) owner :
  joined_native_open custody joined checked = Some owner <->
    custody = true /\ joined = true /\ checked = Some owner.
Proof.
  unfold joined_native_open. destruct (custody && joined) eqn:E.
  - apply andb_true_iff in E. tauto.
  - split; [discriminate|intros (C & J & _); now rewrite C,J in E].
Qed.

(* Root-only replayable block admission, not replay or repair. [headers]
   includes every authentic header from both mirrors of all three slots;
   a malformed authentic header or a conflicting pair fails before this
   check. [arena] binds each retained seal's primary batch; the separate
   [graphs] check authenticates all reachable frames, not just the batch.
   Custody stabilizes these observations for the lifetime of the export.
   A complete userspace candidate necessarily has an authentic header on
   at least one mirror (RedoSeal.exact_successor). *)
Definition all_at_most generations tip := forallb (fun g => Nat.leb g tip) generations.
Definition replayable_clean headers tip exact_pair linked arena graphs
    intent_empty requested held :=
  held && all_at_most headers tip && exact_pair && linked && arena && graphs
    && intent_empty && requested.

Theorem native_replayable_never_downgrades headers tip exact_pair linked arena graphs
    intent_empty requested held newer :
  replayable_clean headers tip exact_pair linked arena graphs intent_empty requested held = true ->
  In newer headers -> newer <= tip.
Proof.
  unfold replayable_clean, all_at_most. intros H G.
  repeat rewrite andb_true_iff in H.
  destruct H as (((((((_ & M) & _) & _) & _) & _) & _) & _).
  apply Nat.leb_le. exact (proj1 (forallb_forall _ _) M newer G).
Qed.

Theorem native_replayable_requires_full_custody_and_bytes headers tip exact_pair linked
    arena graphs intent_empty requested held :
  replayable_clean headers tip exact_pair linked arena graphs intent_empty requested held = true ->
  held = true /\ exact_pair = true /\ linked = true /\ arena = true /\
  graphs = true /\ intent_empty = true /\ requested = true.
Proof. unfold replayable_clean; repeat rewrite andb_true_iff; tauto. Qed.

Theorem native_replayable_pending_intent_refuses headers tip exact_pair linked arena graphs
    requested held :
  replayable_clean headers tip exact_pair linked arena graphs false requested held = false.
Proof. unfold replayable_clean; now rewrite !andb_false_r. Qed.

(* Size changes retain only the same inode's old prefix and zero any growth.
   The adapter gets this projection only after the stable graph receipt. *)
Definition resize_prefix_with {N} (minimum : N -> N -> N) (old size : N) :=
  minimum old size.
Definition resize_prefix := @resize_prefix_with nat Nat.min.
Definition resize_byte {A} (zero : A) (old : list A) (size pos : nat) : option A :=
  if Nat.ltb pos size then
    if Nat.ltb pos (resize_prefix (List.length old) size) then nth_error old pos else Some zero
  else None.
Theorem resize_retains_old_prefix {A} (zero : A) old size pos :
  pos < size -> pos < List.length old -> resize_byte zero old size pos = nth_error old pos.
Proof.
  intros S O. unfold resize_byte,resize_prefix,resize_prefix_with.
  apply Nat.ltb_lt in S as E; rewrite E.
  assert (F : pos < Nat.min (List.length old) size).
  { destruct (Nat.min_spec (List.length old) size) as [[_ ->]|[_ ->]]; assumption. }
  apply Nat.ltb_lt in F. now rewrite F.
Qed.
Theorem resize_zero_extends {A} (zero : A) old size pos :
  List.length old <= pos -> pos < size -> resize_byte zero old size pos = Some zero.
Proof.
  intros O S. unfold resize_byte,resize_prefix,resize_prefix_with.
  apply Nat.ltb_lt in S as E; rewrite E.
  assert (F : Nat.min (List.length old) size <= pos).
  { eapply Nat.le_trans; [apply Nat.le_min_l|exact O]. }
  apply Nat.ltb_ge in F. now rewrite F.
Qed.
Theorem resize_ends_at_size {A} (zero : A) old size pos :
  size <= pos -> resize_byte zero old size pos = None.
Proof. intros H. apply Nat.ltb_ge in H. now unfold resize_byte; rewrite H. Qed.

Definition native_resize_prefix_code := resize_prefix_with
  (fun old size => old ++ ".min(" ++ size ++ ")") "old.len()" "size".
Redirect "native-resize-prefix" Eval vm_compute in native_resize_prefix_code.

(* EOF is taken from the verified current inode under publication exclusion.
   The write returns a copied prefix bounded by the limit at that EOF, not
   by the length or seek position observed before acquiring the lock. *)
Definition append_count_with {N} (minimum subtract : N -> N -> N) limit eof copied :=
  minimum copied (subtract limit eof).
Definition append_count := @append_count_with nat Nat.min Nat.sub.
Definition append_bytes {A} limit (old copied : list A) :=
  (old ++ firstn (append_count limit (List.length old) (List.length copied)) copied)%list.
Theorem append_fits limit {A} (old copied : list A) :
  List.length old <= limit -> List.length (append_bytes limit old copied) <= limit.
Proof.
  intro H. unfold append_bytes. rewrite app_length, firstn_length.
  unfold append_count, append_count_with.
  rewrite Nat.min_l by apply Nat.le_min_l.
  eapply Nat.le_trans; [apply Nat.add_le_mono_l, Nat.le_min_r | now rewrite Nat.add_comm, Nat.sub_add].
Qed.
Theorem append_keeps_old limit {A} (old copied : list A) :
  firstn (List.length old) (append_bytes limit old copied) = old.
Proof. unfold append_bytes. now rewrite firstn_app, firstn_all, Nat.sub_diag, app_nil_r. Qed.
Theorem append_full_is_unchanged {A} (old copied : list A) :
  append_bytes (List.length old) old copied = old.
Proof. unfold append_bytes, append_count, append_count_with. now rewrite Nat.sub_diag, Nat.min_0_r, app_nil_r. Qed.
Theorem two_whole_appends limit {A} (old a b : list A) :
  List.length old + List.length a + List.length b <= limit ->
  append_bytes limit (append_bytes limit old a) b = ((old ++ a) ++ b)%list.
Proof.
  intro H. unfold append_bytes, append_count, append_count_with.
  rewrite Nat.min_l with (n := List.length a) by lia.
  rewrite firstn_all, app_length.
  rewrite Nat.min_l by lia.
  now rewrite firstn_all.
Qed.

Definition native_write_count_code := append_count_with
  (fun copied space => "min(" ++ copied ++ ", " ++ space ++ ")")
  (fun limit pos => limit ++ " - " ++ pos)
  "limit" "start" "copied".
Redirect "native-write-count" Eval vm_compute in native_write_count_code.

(* One verified image substitutes the copied range, with a zero gap only
   when the range starts after EOF. A nonempty accepted count fixes the end. *)
Definition positioned_end_with {N} (maximum plus : N -> N -> N) old pos count :=
  maximum old (plus pos count).
Definition positioned_end := @positioned_end_with nat Nat.max Nat.add.
Definition positioned_byte {A} (zero : A) (old data : list A) (pos q : nat) : option A :=
  if Nat.ltb q (positioned_end (List.length old) pos (List.length data)) then
    if (Nat.leb pos q && Nat.ltb q (pos + List.length data)) then nth_error data (q - pos)
    else if Nat.ltb q (List.length old) then nth_error old q else Some zero
  else None.
Theorem positioned_fits limit old pos copied :
  old <= limit -> pos <= limit -> positioned_end old pos (append_count limit pos copied) <= limit.
Proof. unfold positioned_end, positioned_end_with, append_count, append_count_with; lia. Qed.
Theorem positioned_only_changes_range {A} (zero : A) old data pos q :
  q < List.length old -> (q < pos \/ pos + List.length data <= q) ->
  positioned_byte zero old data pos q = nth_error old q.
Proof.
  intros Old Outside; unfold positioned_byte, positioned_end, positioned_end_with.
  assert (q < Nat.max (List.length old) (pos + List.length data)) as E by lia.
  apply Nat.ltb_lt in E; apply Nat.ltb_lt in Old; rewrite E, Old.
  destruct Outside as [L|R]; [apply Nat.leb_gt in L; now rewrite L|
    apply Nat.ltb_ge in R; now rewrite R, andb_false_r].
Qed.
Theorem positioned_writes_copied_bytes {A} (zero : A) old data pos i :
  i < List.length data -> positioned_byte zero old data pos (pos + i) = nth_error data i.
Proof.
  intro H; unfold positioned_byte, positioned_end, positioned_end_with.
  assert (pos + i < Nat.max (List.length old) (pos + List.length data)) as E by lia.
  assert (pos + i < pos + List.length data) as D by lia.
  assert (pos <= pos + i) as P by lia.
  apply Nat.ltb_lt in E, D; apply Nat.leb_le in P.
  rewrite E, D, P; cbn. now replace (pos + i - pos) with i by lia.
Qed.
Theorem positioned_zero_gap {A} (zero : A) old data pos q :
  List.length old <= q -> q < pos -> positioned_byte zero old data pos q = Some zero.
Proof.
  intros O P; unfold positioned_byte, positioned_end, positioned_end_with.
  assert (q < Nat.max (List.length old) (pos + List.length data)) as E by lia.
  apply Nat.ltb_lt in E; apply Nat.ltb_ge in O; apply Nat.leb_gt in P.
  now rewrite E, O, P.
Qed.
Definition native_positioned_end_code := positioned_end_with
  (fun old end_ => old ++ ".max(" ++ end_ ++ ")")
  (fun pos count => pos ++ " + " ++ count) "old_len" "offset" "data.len()".
Redirect "native-positioned-end" Eval vm_compute in native_positioned_end_code.

(* One birth per transaction: the name and empty inode are a single
   projection of the stable selected generation, not separate events. *)
Definition birth_with {B N} (and_ : B -> B -> B) (greater : N -> N -> B)
    vacant room old candidate := and_ (and_ vacant room) (greater old candidate).
Definition birth := @birth_with bool nat andb Nat.ltb.
Definition visible_birth stable vacant room old candidate :=
  if stable && birth vacant room old candidate then Some (candidate, @nil nat) else None.
Theorem birth_refuses_occupied stable room old candidate :
  visible_birth stable false room old candidate = None.
Proof. unfold visible_birth, birth, birth_with; now rewrite andb_false_r. Qed.
Theorem birth_requires_receipt vacant room old candidate :
  visible_birth false vacant room old candidate = None.
Proof. reflexivity. Qed.
Theorem birth_exact vacant room old candidate stable observed :
  visible_birth stable vacant room old candidate = Some observed <->
  stable = true /\ vacant = true /\ room = true /\ (old < candidate)%nat /\ observed = (candidate, []).
Proof.
  unfold visible_birth, birth, birth_with.
  destruct stable, vacant, room; simpl;
    try (split; [discriminate | intros (?&?&?&?&?); congruence]).
  destruct (Nat.ltb old candidate) eqn:H; simpl.
  - apply Nat.ltb_lt in H.
    split; [intros E; inversion E; auto | intros (_&_&_&_&->); reflexivity].
  - apply Nat.ltb_ge in H.
    split; [discriminate | intros (_&_&_&O&_); lia].
Qed.
Definition fs_birth_code := birth_with
  (fun a b => a ++ " && " ++ b) (fun a b => b ++ " > " ++ a)
  "vacant" "room" "old" "candidate".
Redirect "fs-birth" Eval vm_compute in fs_birth_code.

(* Opt-in append-only filesystem recovery. Equal pairs permit suffix
   reservation; an interrupted rotation may additionally complete the exact
   backed-up tip while retaining the immediately preceding pair. The graph
   walker and the synchronous port supply these witnesses, not the digest. *)
Definition recover_with {B} (both either : B -> B -> B)
    enabled paired backup_tip predecessor primary_safe room :=
  both (both enabled room) (either paired (both (both backup_tip predecessor) primary_safe)).
Definition recover := @recover_with bool andb orb.
Theorem native_recovery_exact enabled paired backup_tip predecessor primary_safe room :
  recover enabled paired backup_tip predecessor primary_safe room = true <->
    enabled = true /\ room = true /\
    (paired = true \/ (backup_tip = true /\ predecessor = true /\ primary_safe = true)).
Proof. unfold recover, recover_with. rewrite !andb_true_iff, orb_true_iff, !andb_true_iff. tauto. Qed.

(* Scanning a suffix never interprets bytes as an acknowledged operation.
   Carry the maximum exclusive end of every nonzero frame. *)
Definition extend_suffix_with {B N} (choose : B -> N -> N -> N)
    (maximum : N -> N -> N) current past nonzero := choose nonzero (maximum current past) current.
Definition extend_suffix := @extend_suffix_with bool nat (fun b x y => if b then x else y) Nat.max.
Fixpoint suffix_end current (observed : list (nat * bool)) :=
  match observed with
  | [] => current
  | (past, nonzero)::rest => suffix_end (extend_suffix current past nonzero) rest
  end.
Theorem suffix_never_retreats current observed : current <= suffix_end current observed.
Proof.
  revert current; induction observed as [|[p b] rest IH]; intro c; simpl; [lia|].
  specialize (IH (extend_suffix c p b)); eapply Nat.le_trans; [|exact IH].
  destruct b; unfold extend_suffix, extend_suffix_with; simpl; lia.
Qed.
Theorem nonzero_frame_never_reused current observed p :
  In (p,true) observed -> p <= suffix_end current observed.
Proof.
  revert current; induction observed as [|[q b] rest IH]; intros c H; [contradiction|].
  simpl in *. destruct H as [E | H].
  - inversion E; subst. eapply Nat.le_trans; [|apply suffix_never_retreats].
    unfold extend_suffix, extend_suffix_with; simpl; lia.
  - now apply IH.
Qed.
Theorem recovery_allocator_follows_nonzero current observed p block :
  In (p,true) observed -> 0 < block -> p < suffix_end current observed + block.
Proof. intros H B; apply nonzero_frame_never_reused with (current:=current) in H; lia. Qed.

Definition native_recover_code := recover_with
 (fun x y => "(" ++ x ++ " && " ++ y ++ ")") (fun x y => "(" ++ x ++ " || " ++ y ++ ")")
 "enabled" "paired" "backup_tip" "predecessor" "primary_safe" "room".
Redirect "native-recover" Eval vm_compute in native_recover_code.
Definition native_suffix_step_code := extend_suffix_with
 (fun b x y => "if " ++ b ++ " { " ++ x ++ " } else { " ++ y ++ " }")
 (fun x y => x ++ ".max(" ++ y ++ ")") "next" "past" "nonzero".
Redirect "native-suffix-step" Eval vm_compute in native_suffix_step_code.
