(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith List Bool Lia.
Import ListNotations.

(* Signed nanoseconds, after filesystem clock quantization. The daily relatime
   test compares the seconds fields, not elapsed nanoseconds. *)
Open Scope Z_scope.
Record stamp {A : Type} := Times { access : A; modify : A; change : A }.
Arguments Times {A} _ _ _.

Inductive policy := Relative | Strict | Never.
Definition second t := t / 1000000000.
Definition due now t := (access t <=? modify t) || (access t <=? change t) ||
  (86400 <=? second now - second (access t)).
Definition read_time writable nodir isdir p now t :=
  if writable && negb (nodir && isdir) &&
     match p with Relative => due now t | Strict => true | Never => false end
  then Times now (modify t) (change t) else t.
Theorem due_exact now t : due now t = true <-> access t <= modify t \/
  access t <= change t \/ second (access t) + 86400 <= second now.
Proof. unfold due; rewrite !orb_true_iff, !Z.leb_le. lia. Qed.
Theorem read_only nodir isdir p now t : read_time false nodir isdir p now t = t.
Proof. reflexivity. Qed.
Theorem no_directory_atime w p now t : read_time w true true p now t = t.
Proof. now destruct w. Qed.
Theorem relatime_second first later t : due first t = true ->
  modify t < first -> change t < first -> second later < second first + 86400 ->
  let after := read_time true false false Relative first t in
  after = Times first (modify t) (change t) /\ read_time true false false Relative later after = after.
Proof.
  intros D M C Fresh. unfold read_time; cbn [andb negb]; rewrite D. split; [reflexivity|].
  unfold due; cbn [access modify change].
  destruct (Z.leb_spec first (modify t)), (Z.leb_spec first (change t)),
    (Z.leb_spec 86400 (second later - second first)); cbn; congruence || lia.
Qed.

(* The observable comparison doesn't decide update policy from elapsed wall
   time: it compares the three returned fields separately, at full precision. *)
Inductive mask := Same | AccessOnly | WriteTimes | ChangeOnly.
Definition changes m := match m with Same => (false,false,false)
  | AccessOnly => (true,false,false) | WriteTimes => (false,true,true)
  | ChangeOnly => (false,false,true) end.
Definition delta {A} (eqb : A -> A -> bool) (a b : @stamp A) :=
  (negb (eqb (access a) (access b)), negb (eqb (modify a) (modify b)),
   negb (eqb (change a) (change b))).
Lemma unchanged a b : delta Z.eqb a b = changes Same <-> a = b.
Proof.
  destruct a as [a m c], b as [a' m' c']; unfold delta, changes; cbn.
  destruct (Z.eqb_spec a a'), (Z.eqb_spec m m'), (Z.eqb_spec c c'); cbn; intuition congruence.
Qed.
Lemma strict_access now t : access t <> now ->
  delta Z.eqb t (read_time true false false Strict now t) = changes AccessOnly.
Proof. destruct t as [a m c]. cbn; intro Ne. unfold delta; cbn. rewrite !Z.eqb_refl. destruct (Z.eqb_spec a now); cbn; congruence. Qed.
Theorem noatime_read w nodir isdir now t : read_time w nodir isdir Never now t = t.
Proof. unfold read_time. now rewrite andb_false_r. Qed.

(* COPY_FILE_RANGE carries a handle but no current source open flags.
   A nonempty partial copy uses the no-atime flag saved at open. *)
Definition partial_copy_source_time (read_bytes open_noatime writable : bool) p now t :=
  if read_bytes && negb open_noatime then read_time writable false false p now t else t.

Theorem partial_copy_open_noatime_preserves_source read_bytes writable p now t :
  partial_copy_source_time read_bytes true writable p now t = t.
Proof. now destruct read_bytes. Qed.

Theorem empty_partial_copy_preserves_source open_noatime writable p now t :
  partial_copy_source_time false open_noatime writable p now t = t.
Proof. reflexivity. Qed.

Theorem ordinary_partial_copy_uses_read_policy writable p now t :
  partial_copy_source_time true false writable p now t = read_time writable false false p now t.
Proof. reflexivity. Qed.

Print Assumptions partial_copy_open_noatime_preserves_source.
Print Assumptions empty_partial_copy_preserves_source.
Print Assumptions ordinary_partial_copy_uses_read_policy.

(* Whole-file clones and holes represent a successful nonempty copy even
   when the implementation shares content or does not read payload bytes. *)
Inductive copy_path := SharedContent | SparseHole | ByteCopy.
Definition copy_made_progress path :=
  match path with SharedContent | SparseHole => fun _ : bool => true
                | ByteCopy => fun read_bytes => read_bytes end.
Definition copy_source_time path read_bytes open_noatime writable p now t :=
  partial_copy_source_time (copy_made_progress path read_bytes) open_noatime writable p now t.

Theorem noatime_on_every_copy_path path read_bytes writable p now t :
  copy_source_time path read_bytes true writable p now t = t.
Proof. apply partial_copy_open_noatime_preserves_source. Qed.

Theorem ordinary_whole_copy_uses_read_policy read_bytes writable p now t :
  copy_source_time SharedContent read_bytes false writable p now t =
  read_time writable false false p now t.
Proof. reflexivity. Qed.

Print Assumptions noatime_on_every_copy_path.
Print Assumptions ordinary_whole_copy_uses_read_policy.

(* Suppressing a lifecycle hint must not consume the pending write hint:
   an ordinary descriptor can still use it on a later access. *)
Definition relatime_handle_hint (local_linux open_noatime pending : bool)
    now t :=
  if local_linux && open_noatime then (pending, t)
  else (false, if pending then Times now (modify t) (change t)
              else read_time true false false Relative now t).

Theorem noatime_lifecycle_preserves_times_and_hint pending now t :
  relatime_handle_hint true true pending now t = (pending, t).
Proof. reflexivity. Qed.

Theorem ordinary_lifecycle_can_use_pending_hint now t :
  relatime_handle_hint true false true now t = (false, Times now (modify t) (change t)).
Proof. reflexivity. Qed.

Print Assumptions noatime_lifecycle_preserves_times_and_hint.
Print Assumptions ordinary_lifecycle_can_use_pending_hint.

(* An observed read uses the flag on the request, independent of how the
   descriptor was opened. Suppression leaves bytes and the hint alone. *)
Definition relatime_read_reply (local_linux current_noatime record_access pending : bool)
    now t (bytes : list nat) :=
  (bytes, if record_access then relatime_handle_hint local_linux current_noatime pending now t
          else (pending, t)).

Theorem observed_noatime_read_preserves_bytes_times_and_hint record_access pending now t bytes :
  relatime_read_reply true true record_access pending now t bytes = (bytes, (pending, t)).
Proof. now destruct record_access. Qed.

Theorem clearing_observed_noatime_restores_read_policy now t bytes :
  relatime_read_reply true false true false now t bytes =
    (bytes, (false, read_time true false false Relative now t)).
Proof. reflexivity. Qed.

Print Assumptions observed_noatime_read_preserves_bytes_times_and_hint.
Print Assumptions clearing_observed_noatime_restores_read_policy.

(* Readlink observes the link inode, not the referent. Errors do not record
   access. The regular read policy governs a successfully read link. *)
Definition readlink_times (succeeded writable : bool) p now (link referent : @stamp Z) :=
  (if succeeded then read_time writable false false p now link else link, referent).

Theorem strict_readlink_changes_only_link_atime now link referent :
  readlink_times true true Strict now link referent =
    (Times now (modify link) (change link), referent).
Proof. reflexivity. Qed.

Theorem refused_or_readonly_readlink_preserves_times success writable p now link referent :
  success = false \/ writable = false ->
  readlink_times success writable p now link referent = (link, referent).
Proof. intros [-> | ->]; [reflexivity | now destruct success]. Qed.

Theorem noatime_readlink_preserves_times success writable now link referent :
  readlink_times success writable Never now link referent = (link, referent).
Proof. destruct success; [unfold readlink_times; now rewrite noatime_read | reflexivity]. Qed.

Print Assumptions strict_readlink_changes_only_link_atime.
Print Assumptions refused_or_readonly_readlink_preserves_times.
Print Assumptions noatime_readlink_preserves_times.

(* File writeback does not decide when directory enumeration records access. *)
Definition directory_read_time (_file_writeback : bool) writable nodir p now t :=
  read_time writable nodir true p now t.

Theorem writeback_directory_relatime_updates_when_due now t :
  due now t = true ->
  directory_read_time true true false Relative now t = Times now (modify t) (change t).
Proof. intro H. unfold directory_read_time, read_time. now cbn [andb negb]; rewrite H. Qed.

Theorem writeback_directory_relatime_preserves_suppressed writable now t :
  directory_read_time true writable true Relative now t = t.
Proof. apply no_directory_atime. Qed.

Print Assumptions writeback_directory_relatime_updates_when_due.
Print Assumptions writeback_directory_relatime_preserves_suppressed.

(* READDIR and READDIRPLUS use the current request flag, not the flag at
   OPENDIR. The flag affects only the timestamp, not the entries. *)
Definition directory_request_result (local_linux current_noatime writable nodir : bool)
    p now t (entries : list nat) :=
  (entries,
   if local_linux && current_noatime then t
   else read_time writable nodir true p now t).

Theorem noatime_directory_request_preserves_entries_and_times writable nodir p now t entries :
  directory_request_result true true writable nodir p now t entries = (entries, t).
Proof. reflexivity. Qed.

Theorem clearing_directory_noatime_restores_read_policy writable nodir p now t entries :
  directory_request_result true false writable nodir p now t entries =
  (entries, read_time writable nodir true p now t).
Proof. reflexivity. Qed.

Theorem directory_request_flag_does_not_change_other_carriers noatime writable nodir p now t entries :
  directory_request_result false noatime writable nodir p now t entries =
  directory_request_result false false writable nodir p now t entries.
Proof. reflexivity. Qed.

Print Assumptions noatime_directory_request_preserves_entries_and_times.
Print Assumptions clearing_directory_noatime_restores_read_policy.
Print Assumptions directory_request_flag_does_not_change_other_carriers.

Definition write_time (now : Z) t := Times (access t) now now.
Definition rename_time (now : Z) t := Times (access t) (modify t) now.

(* An admitted mode or ownership request counts even when the value stays equal. *)
Definition mode_or_owner_time (requested : bool) (explicit : option Z) now t :=
  match explicit with
  | Some c => Times (access t) (modify t) c
  | None => if requested then Times (access t) (modify t) (Z.max now (change t + 1)) else t
  end.

Lemma same_mode_chmod_advances_only_ctime now t :
  let after := mode_or_owner_time true None now t in
  access after = access t /\ modify after = modify t /\ change t < change after.
Proof. simpl; intuition lia. Qed.

Lemma absent_mode_and_ctime_keep_times now t : mode_or_owner_time false None now t = t.
Proof. reflexivity. Qed.

Lemma explicit_chmod_ctime_wins requested c now t :
  change (mode_or_owner_time requested (Some c) now t) = c.
Proof. reflexivity. Qed.

Print Assumptions same_mode_chmod_advances_only_ctime.
Print Assumptions absent_mode_and_ctime_keep_times.
Print Assumptions explicit_chmod_ctime_wins.

Definition chown_time uid_requested gid_requested explicit now t :=
  mode_or_owner_time (uid_requested || gid_requested) explicit now t.

Lemma same_owner_chown_advances_only_ctime uid_requested gid_requested now t :
  uid_requested || gid_requested = true ->
  let after := chown_time uid_requested gid_requested None now t in
  access after = access t /\ modify after = modify t /\ change t < change after.
Proof. intro Requested. unfold chown_time. rewrite Requested. apply same_mode_chmod_advances_only_ctime. Qed.

Lemma explicit_chown_ctime_wins uid_requested gid_requested c now t :
  change (chown_time uid_requested gid_requested (Some c) now t) = c.
Proof. reflexivity. Qed.

Print Assumptions same_owner_chown_advances_only_ctime.
Print Assumptions explicit_chown_ctime_wins.

(* The adapter supplies a missing ctime only for a local mounted request
   with at least one selected timestamp and all selected values equal. *)
Definition equal_mounted_time (local equal atime_selected mtime_selected : bool)
    (explicit : option Z) now t :=
  mode_or_owner_time (local && equal && (atime_selected || mtime_selected)) explicit now t.

Lemma equal_mounted_setter_advances_ctime a m now t :
  a || m = true ->
  let after := equal_mounted_time true true a m None now t in
  access after = access t /\ modify after = modify t /\ change t < change after.
Proof. intro Selected. unfold equal_mounted_time. simpl. rewrite Selected.
  apply same_mode_chmod_advances_only_ctime. Qed.

Lemma both_omitted_mounted_setter_keeps_times local equal now t :
  equal_mounted_time local equal false false None now t = t.
Proof. destruct local, equal; reflexivity. Qed.

Lemma explicit_mounted_ctime_wins local equal a m c now t :
  change (equal_mounted_time local equal a m (Some c) now t) = c.
Proof. reflexivity. Qed.

Print Assumptions equal_mounted_setter_advances_ctime.
Print Assumptions both_omitted_mounted_setter_keeps_times.
Print Assumptions explicit_mounted_ctime_wins.

(* generic/087: this local mount case has no privilege bypass, ACL,
   immutable flag, or traversal refusal. The caller supplies owner status
   and effective write access; the check does not derive permissions. *)
Inductive time_request := CurrentTime | ExplicitTimes.
Inductive time_decision := TimeAllowed | WriteDenied | OwnerRequired.

Definition admit_times (owner may_write : bool) (request : time_request) :=
  if owner then TimeAllowed
  else match request with
       | CurrentTime => if may_write then TimeAllowed else WriteDenied
       | ExplicitTimes => OwnerRequired
       end.

Definition apply_times (decision : time_decision) (before proposed : @stamp Z) :=
  match decision with TimeAllowed => proposed | _ => before end.

Theorem utime_permission_matrix :
  map (fun '(owner, write, request) => admit_times owner write request)
    [(true, true, CurrentTime); (true, true, ExplicitTimes);
     (false, false, CurrentTime); (false, false, ExplicitTimes);
     (false, true, CurrentTime); (false, true, ExplicitTimes)] =
  [TimeAllowed; TimeAllowed; WriteDenied; OwnerRequired; TimeAllowed; OwnerRequired].
Proof. reflexivity. Qed.

Theorem denied_utime_keeps_times owner write request before proposed :
  admit_times owner write request <> TimeAllowed ->
  apply_times (admit_times owner write request) before proposed = before.
Proof. destruct (admit_times owner write request); intuition. Qed.

Print Assumptions utime_permission_matrix.
Print Assumptions denied_utime_keeps_times.

Lemma content_or_entry_change (now : Z) t : modify t <> now -> change t <> now ->
  delta Z.eqb t (write_time now t) = changes WriteTimes.
Proof.
  destruct t as [a m c]. intros M C. cbn in M,C. unfold delta, write_time; cbn. rewrite Z.eqb_refl.
  rewrite (proj2 (Z.eqb_neq _ _) M), (proj2 (Z.eqb_neq _ _) C). reflexivity.
Qed.
Lemma renamed (now : Z) t : change t <> now ->
  delta Z.eqb t (rename_time now t) = changes ChangeOnly.
Proof.
  destruct t as [a m c]. intro C. cbn in C. unfold delta, rename_time; cbn. rewrite !Z.eqb_refl.
  rewrite (proj2 (Z.eqb_neq _ _) C). reflexivity.
Qed.
Close Scope Z_scope.

(* Index zero is unused; references are absolute, one-based sample positions.
   The same object can have a different path after the rename. *)
Inductive path := File1 | Renamed | Dir2 | File2 | File3.
Definition sample := (path * option (nat * mask))%type.
Definition row : list sample := [
 (File1,None); (File1,Some (1,AccessOnly)); (File1,Some (2,Same)); (File1,Some (3,Same));
 (Dir2,None); (Dir2,Some (5,WriteTimes)); (File2,None); (File2,Some (7,AccessOnly));
 (Dir2,Some (6,Same)); (File3,None); (File3,Some (10,Same));
 (File1,None); (File1,Some (12,WriteTimes)); (Renamed,Some (13,ChangeOnly));
 (File3,Some (11,AccessOnly)); (File3,Some (15,AccessOnly));
 (Dir2,None); (File3,None); (Dir2,Some (17,Same)); (File3,Some (18,Same))].
Definition inode p := match p with Renamed => File1 | _ => p end.
Fixpoint well_scoped (seen : list path) (samples : list sample) : Prop := match samples with
  | [] => True | (p,ref)::rest =>
    (match ref with None => True | Some (i,_) => 0 < i /\ nth_error seen (i-1) = Some (inode p) end) /\
    well_scoped (seen ++ [inode p]) rest end.
Theorem row_references_prior_inode : well_scoped [] row.
Proof. vm_compute; repeat split; lia. Qed.

Definition path_eq : forall p q : path, {p=q}+{p<>q}.
Proof. decide equality. Defined.
Definition mask_eq : forall x y : bool * bool * bool, {x=y}+{x<>y}.
Proof. repeat decide equality. Defined.
Section Observations.
Context {A : Type} (eqb : A -> A -> bool).
Definition observed := (path * @stamp A)%type.
Definition fits seen (p : path) (r : option (nat * mask)) (o : observed) :=
  fst o = p /\ match r with None => True | Some (i,m) => exists prior,
    i > 0 /\ nth_error seen (i-1) = Some prior /\ delta eqb prior (snd o) = changes m end.
Definition fitsb seen p r (o : observed) :=
  if path_eq (fst o) p then match r with
    | None => true | Some (0,_) => false | Some (S i,m) => match nth_error seen i with
      | None => false | Some b => if mask_eq (delta eqb b (snd o)) (changes m) then true else false end end
  else false.
Lemma fitsb_exact s p r o : fitsb s p r o = true <-> fits s p r o.
Proof.
  unfold fitsb, fits. destruct path_eq as [E|Ne]; [|intuition discriminate].
  destruct r as [[[|i] m]|]; cbn -[mask_eq delta]; try tauto.
  - split; [discriminate|intros [_ [x [N _]]]; lia].
  - rewrite Nat.sub_0_r. destruct (nth_error s i) as [b|]; [destruct (mask_eq (delta eqb b (snd o)) (changes m))|];
      split; try discriminate; try (intros [_ [x [_ [F D]]]]; congruence).
    + intro. split; [exact E|exists b; repeat split; auto; lia].
Qed.
Fixpoint check seen plan obs := match plan,obs with
  | [],[] => true | (p,r)::ps, o::os => fitsb seen p r o && check (seen ++ [snd o]) ps os
  | _,_ => false end.
Inductive conforms : list (@stamp A) -> list sample -> list observed -> Prop :=
  | Complete s : conforms s [] []
  | Next s p r ps o os : fits s p r o -> conforms (s ++ [snd o]) ps os ->
                         conforms s ((p,r)::ps) (o::os).
Theorem check_exact s ps os : check s ps os = true <-> conforms s ps os.
Proof.
  revert s os. induction ps as [|[p r] ps IH]; intros s [|o os]; cbn;
    try (split; [discriminate|inversion 1]); try (split; [constructor|reflexivity]).
  rewrite andb_true_iff, fitsb_exact, IH. split; [intros [F Rest]; now constructor|inversion 1; auto].
Qed.
(* Wrong or missing capture sites are not evidence about inode timestamps. *)
Inductive verdict := Match | FieldMismatch | Incomplete.
Definition classify seen plan (obs : list observed) :=
  if list_eq_dec path_eq (map fst plan) (map fst obs) then
    if check seen plan obs then Match else FieldMismatch
  else Incomplete.
Lemma conforms_paths s ps os : conforms s ps os -> map fst ps = map fst os.
Proof. induction 1 as [|s p r ps o os [E _] _ IH]; cbn; congruence. Qed.
Theorem classify_exact s ps os :
  (classify s ps os = Match <-> conforms s ps os) /\
  (classify s ps os = FieldMismatch <-> map fst ps = map fst os /\ ~ conforms s ps os) /\
  (classify s ps os = Incomplete <-> map fst ps <> map fst os).
Proof.
  unfold classify. destruct (list_eq_dec _ _ _) as [E|N].
  - destruct (check s ps os) eqn:C.
    + apply check_exact in C. intuition congruence.
    + assert (~ conforms s ps os) by (intro H; apply check_exact in H; congruence).
      intuition congruence.
  - assert (~ conforms s ps os) by (intro H; apply conforms_paths in H; contradiction).
    intuition congruence.
Qed.
End Observations.

(* Effective scratch policies at the 20 stat calls in the non-Btrfs row.
   Absence of a policy witness is not a timestamp contradiction. *)
Inductive mount_phase := RelRW | NodiRW | NoRW | StrictRW | StrictRO | NoRO.
Definition rw_phases := repeat RelRW 3 ++ repeat NodiRW 6 ++ repeat NoRW 5 ++ repeat StrictRW 4.
Definition phases := rw_phases ++ repeat StrictRO 2.
Lemma phases_cover_row : length phases = length row. Proof. reflexivity. Qed.
Definition phase_eq : forall x y : mount_phase, {x=y}+{x<>y}.
Proof. decide equality. Defined.
(* A receipt is indexed by the next one-based stat site. Both accesses on
   the read-only mount finish before either of the last two stats. *)
Inductive access_op := ReadFile (p : path) | ListDir (p : path).
Definition receipts : list (nat * access_op) :=
  [(2,ReadFile File1); (3,ReadFile File1); (8,ReadFile File2);
   (11,ReadFile File3); (15,ReadFile File3); (16,ReadFile File3);
   (19,ListDir Dir2); (19,ReadFile File3)].
Definition receipt_eq : forall x y : nat * access_op, {x=y}+{x<>y}.
Proof. repeat decide equality. Defined.
Definition on_scratch {A : Type} (eqb : A -> A -> bool) accesses seen_modes samples :=
  if list_eq_dec receipt_eq accesses receipts then
    if list_eq_dec phase_eq seen_modes phases then classify eqb [] row samples else Incomplete
  else Incomplete.
Theorem on_scratch_exact {A : Type} (eqb : A -> A -> bool) a modes samples :
  (on_scratch eqb a modes samples = Match <-> a = receipts /\ modes = phases /\ conforms eqb [] row samples) /\
  (on_scratch eqb a modes samples = FieldMismatch <-> a = receipts /\ modes = phases /\
     map fst row = map fst samples /\ ~ conforms eqb [] row samples) /\
  (on_scratch eqb a modes samples = Incomplete <-> a <> receipts \/ modes <> phases \/ map fst row <> map fst samples).
Proof.
  pose proof (classify_exact eqb [] row samples). unfold on_scratch.
  repeat destruct list_eq_dec; intuition congruence.
Qed.

(* All timestamp comparisons can match even when noatime, not strictatime,
   was active during the last two samples. This is diagnostic only. *)
Definition no_ro_phases := rw_phases ++ repeat NoRO 2.
Definition matched_under_no_ro {A : Type} (eqb : A -> A -> bool) a modes samples :=
  if list_eq_dec receipt_eq a receipts then
    if list_eq_dec phase_eq modes no_ro_phases then check eqb [] row samples else false
  else false.
Theorem matched_under_no_ro_exact {A : Type} (eqb : A -> A -> bool) a modes samples :
  matched_under_no_ro eqb a modes samples = true <-> a = receipts /\ modes = no_ro_phases /\ conforms eqb [] row samples.
Proof.
  unfold matched_under_no_ro. repeat destruct list_eq_dec; try rewrite check_exact; intuition congruence.
Qed.
Theorem no_ro_is_not_a_pass {A : Type} (eqb : A -> A -> bool) a samples :
  on_scratch eqb a no_ro_phases samples = Incomplete.
Proof. unfold on_scratch. destruct list_eq_dec; reflexivity. Qed.
