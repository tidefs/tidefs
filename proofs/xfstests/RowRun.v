(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.

(* Upstream check v2023.05.14, one section. `try` includes tests that
   subsequently created .notrun; an expunged test did not enter `try`.
   Work in row identities, before the trusted rendering of the name. *)
Inductive outcome := Passed | Skipped | Failed.
Definition tried := list (nat * outcome).
Inductive record := Ran (ids : list nat) | Interrupted | NotRun (ids : list nat)
                 | Failures (ids : list nat) | PassedAll (n : nat) | FailedOf (n total : nat).
Fixpoint skipped (t : tried) := match t with [] => []
  | (i,Skipped)::xs => i :: skipped xs | _::xs => skipped xs end.
Fixpoint failed (t : tried) := match t with [] => []
  | (i,Failed)::xs => i :: failed xs | _::xs => failed xs end.
Definition nonempty {A B} (f : list A -> B) xs := match xs with [] => [] | _ => [f xs] end.
Definition summary (stop : bool) (t : tried) :=
  nonempty Ran (map fst t) ++ (if stop then [Interrupted] else []) ++
  nonempty NotRun (skipped t) ++ match failed t with
  | [] => [PassedAll (length t)]
  | bad => [Failures bad; FailedOf (length bad) (length t)] end.
Definition accepts row rc records := match records with
  | [Ran [r]; PassedAll 1] => (rc =? 0) && (r =? row) | _ => false end.
Theorem pass_exact row rc stop t : accepts row rc (summary stop t) = true <->
  rc = 0 /\ stop = false /\ t = [(row, Passed)].
Proof.
  destruct t as [|[r o] [|a more]]; try destruct o; destruct stop;
    cbn [summary nonempty map fst skipped failed length app accepts];
    try (split; [discriminate|intros [_ [S T]]; congruence]).
  rewrite andb_true_iff, !Nat.eqb_eq. intuition congruence.
Qed.

Definition accepts_skip row rc records := match records with
  | [Ran [r]; NotRun [s]; PassedAll 1] => (rc =? 0) && (r =? row) && (s =? row)
  | _ => false end.
Theorem skip_exact row rc stop t : accepts_skip row rc (summary stop t) = true <->
  rc = 0 /\ stop = false /\ t = [(row, Skipped)].
Proof.
  destruct t as [|[r o] [|a more]]; try destruct o; destruct stop;
    cbn [summary nonempty map fst skipped failed length app accepts_skip];
    try (split; [discriminate|intros [_ [S T]]; congruence]).
  rewrite !andb_true_iff, !Nat.eqb_eq. intuition congruence.
Qed.

Definition accepts_failure row rc records := match records with
  | [Ran [r]; Failures [f]; FailedOf 1 1] => (rc =? 1) && (r =? row) && (f =? row)
  | _ => false end.
Theorem failure_exact row rc stop t : accepts_failure row rc (summary stop t) = true <->
  rc = 1 /\ stop = false /\ t = [(row, Failed)].
Proof.
  destruct t as [|[r o] [|a more]]; try destruct o; destruct stop;
    cbn [summary nonempty map fst skipped failed length app accepts_failure];
    try (split; [discriminate|intros [_ [S T]]; congruence]).
  rewrite !andb_true_iff, !Nat.eqb_eq. intuition congruence.
Qed.

(* The guest can emit a second outcome for a row (e.g. failure during
   cleanup). Only an exact identity contributes; absence is not success. *)
Inductive verdict := Good | Skip | Unsupported | Blocked | Failure.
Definition severity v := match v with Good => 0 | Skip => 1 | Unsupported => 2
  | Blocked => 3 | Failure => 4 end.
Definition worse a b := if severity a <? severity b then b else a.
Fixpoint reported key (rows : list (nat * verdict)) : option verdict :=
  match rows with [] => None | (k,v)::rest =>
    let r := reported key rest in
    if k =? key then Some (match r with None => v | Some w => worse v w end) else r end.
Lemma worse_good a b : worse a b = Good <-> a = Good /\ b = Good.
Proof. destruct a,b; simpl; intuition discriminate. Qed.
Lemma absent_exact key rows : reported key rows = None <-> ~In key (map fst rows).
Proof.
  induction rows as [|[k v] tl IH]; cbn; [tauto|].
  destruct (Nat.eqb_spec k key); intuition congruence.
Qed.
Theorem report_pass_exact key rows : reported key rows = Some Good <->
  In key (map fst rows) /\ (forall v, In (key,v) rows -> v = Good).
Proof.
  induction rows as [|[k v] tl IH]; cbn; [intuition discriminate|].
  destruct (Nat.eqb_spec k key) as [->|Ne].
  - destruct (reported key tl) as [w|] eqn:R.
    + split.
      * intros [= E]. apply worse_good in E as [-> ->]. destruct (proj1 IH eq_refl) as [_ Only].
        split; [auto|]. intros x [H|H]; [congruence|auto].
      * intros [_ Only]. assert (v = Good) as -> by (apply Only; auto).
        assert (In key (map fst tl)) as Seen.
        { destruct (in_dec Nat.eq_dec key (map fst tl)); [assumption|].
          apply (proj2 (absent_exact _ _)) in n; congruence. }
        assert (Some w = Some Good) as E by (apply IH; firstorder).
        injection E as ->. reflexivity.
    + apply absent_exact in R. split.
      * intros [= ->]. split; [auto|]. intros x [H|H]; [congruence|].
        exfalso; apply R. change (In (fst (key,x)) (map fst tl)); now apply in_map.
      * intros [_ Only]. f_equal. apply Only; auto.
  - rewrite IH. split; intros [Seen Only]; split; firstorder congruence.
Qed.

(* Diagnostics are display data. Re-encoding them must not change the
   exact row identity, verdict, or order used by the host report. *)
Definition encode_diagnostics {A B} (encode : A -> B)
    (rows : list ((nat * verdict) * A)) : list ((nat * verdict) * B) :=
  map (fun '(result, detail) => (result, encode detail)) rows.

Theorem report_results_ignore_diagnostic_encoding A B (encode : A -> B) rows :
  map fst (encode_diagnostics encode rows) = map fst rows.
Proof.
  induction rows as [|[result detail] rest IH]; simpl; now try rewrite IH.
Qed.
Print Assumptions report_results_ignore_diagnostic_encoding.

(* The wrapper preserves row evidence and records incomplete VM completion
   under a separate host key, before reducing the report. *)
Definition completed_vm (timed_out : bool) (rc : nat) (guest_done : bool) :=
  negb timed_out && (rc =? 0) && guest_done.

Definition record_vm_completion (host : nat) timed_out rc guest_done rows :=
  if completed_vm timed_out rc guest_done then rows else (host, Blocked) :: rows.

Theorem interrupted_vm_is_blocked host timed_out rc guest_done rows :
  completed_vm timed_out rc guest_done = false ->
  ~ In host (map fst rows) ->
  reported host (record_vm_completion host timed_out rc guest_done rows) = Some Blocked.
Proof.
  intros H Fresh. unfold record_vm_completion. rewrite H. cbn.
  rewrite Nat.eqb_refl, (proj2 (absent_exact host rows) Fresh). reflexivity.
Qed.

Theorem vm_completion_preserves_guest host row timed_out rc guest_done rows :
  row <> host ->
  reported row (record_vm_completion host timed_out rc guest_done rows) = reported row rows.
Proof.
  intros H. unfold record_vm_completion. destruct (completed_vm timed_out rc guest_done).
  - reflexivity.
  - cbn [reported fst]. now rewrite (proj2 (Nat.eqb_neq host row) (not_eq_sym H)).
Qed.

Theorem vm_completion_requires_guest_done timed_out rc guest_done :
  completed_vm timed_out rc guest_done = true <->
  timed_out = false /\ rc = 0 /\ guest_done = true.
Proof.
  unfold completed_vm. rewrite !andb_true_iff, negb_true_iff, Nat.eqb_eq.
  tauto.
Qed.
Print Assumptions vm_completion_requires_guest_done.
Print Assumptions interrupted_vm_is_blocked.
Print Assumptions vm_completion_preserves_guest.

(* The host has already parsed each literal row as one identity. Staging
   takes exactly the nonempty list in its original order, or no list. *)
Fixpoint distinct_requests (rows : list nat) : bool :=
  match rows with
  | [] => true
  | row :: rest => negb (existsb (Nat.eqb row) rest) && distinct_requests rest
  end.

Lemma distinct_requests_exact rows : distinct_requests rows = true <-> NoDup rows.
Proof.
  induction rows as [|row rest IH]; cbn.
  - split; [constructor | reflexivity].
  - rewrite andb_true_iff, negb_true_iff, IH.
    assert (E: existsb (Nat.eqb row) rest = true <-> In row rest).
    { rewrite existsb_exists. split.
      - intros [x [I Eq]]. apply Nat.eqb_eq in Eq. now subst x.
      - intro I. exists row. now rewrite Nat.eqb_refl. }
    split.
    + intros [A B]. constructor; [intro I; apply E in I; congruence | exact B].
    + intro D. inversion D as [|? ? N R]. split; [|exact R].
      destruct (existsb (Nat.eqb row) rest); [exfalso; apply N, E; reflexivity | reflexivity].
Qed.

Definition admit_requests (rows : list nat) : option (list nat) :=
  match rows with
  | [] => None
  | _ :: _ => if distinct_requests rows then Some rows else None
  end.

Theorem admitted_requests_exact rows staged :
  admit_requests rows = Some staged <-> rows <> [] /\ NoDup rows /\ staged = rows.
Proof.
  destruct rows as [|row rest].
  - cbn; intuition discriminate.
  - change ((if distinct_requests (row :: rest) then Some (row :: rest) else None)
            = Some staged <-> row :: rest <> [] /\ NoDup (row :: rest) /\ staged = row :: rest).
    destruct (distinct_requests (row :: rest)) eqn:D.
    + split.
      * intro E. inversion E; subst staged.
        repeat split; [discriminate | now apply distinct_requests_exact].
      * intros [_ [_ ->]]. reflexivity.
    + split; [discriminate|intros [_ [N _]]].
      apply distinct_requests_exact in N. congruence.
Qed.

Print Assumptions admitted_requests_exact.

(* The local scoreboard consumes only stdout. An unread diagnostic pipe
   has finite capacity; the discard sink places no such limit on a writer.
   This models that one source of blocking, not process termination. *)
Inductive diagnostic_sink := UnreadPipe (capacity : nat) | Discard.
Definition diagnostics_fit sink bytes :=
  match sink with UnreadPipe capacity => bytes <=? capacity | Discard => true end.

Theorem unread_diagnostic_pipe_blocks capacity bytes :
  capacity < bytes -> diagnostics_fit (UnreadPipe capacity) bytes = false.
Proof. apply Nat.leb_gt. Qed.

Theorem discarded_diagnostics_do_not_block bytes : diagnostics_fit Discard bytes = true.
Proof. reflexivity. Qed.

Print Assumptions unread_diagnostic_pipe_blocks.
Print Assumptions discarded_diagnostics_do_not_block.

(* JSON string payloads are data, not structure. Abstract the concrete
   spellings of escape sequences; each quotes exactly one character. *)
Inductive json_char := Literal (c : nat) | Escaped (c : nat).
Definition needs_json_escape c := (c <? 32) || (c =? 34) || (c =? 92).
Definition encode_json_char c :=
  if needs_json_escape c then Escaped c else Literal c.
Definition decode_json_char u := match u with Literal c | Escaped c => c end.

Theorem json_string_round_trip text :
  map decode_json_char (map encode_json_char text) = text.
Proof.
  induction text as [|c rest IH]; simpl; [reflexivity|].
  rewrite IH. unfold encode_json_char. now destruct (needs_json_escape c).
Qed.

Theorem json_string_never_exposes_unescaped_structure c text :
  needs_json_escape c = true -> ~ In (Literal c) (map encode_json_char text).
Proof.
  intros Escape. induction text as [|d rest IH]; simpl; [tauto|].
  intros [First|Later]; [|now apply IH].
  unfold encode_json_char in First.
  destruct (needs_json_escape d) eqn:Test; [discriminate|].
  injection First as ->. congruence.
Qed.

(* On the local scoreboard, an explicit output mismatch takes precedence
   over any time printed by check. Keep an explicit run failure distinct. *)
Inductive local_outcome := LocalPass | LocalSkip | LocalFail | LocalDiff.
Definition local_row skipped failed mismatch timed :=
  if skipped : bool then LocalSkip else if failed : bool then LocalFail
  else if mismatch : bool then LocalDiff else if timed : bool then LocalPass else LocalSkip.

Theorem local_mismatch_never_passes skipped failed timed :
  local_row skipped failed true timed <> LocalPass.
Proof. destruct skipped, failed; discriminate. Qed.

Theorem local_unfailed_mismatch_is_diff timed : local_row false false true timed = LocalDiff.
Proof. reflexivity. Qed.

Print Assumptions local_mismatch_never_passes.
Print Assumptions local_unfailed_mismatch_is_diff.

(* Remove the optional prior duration and the leading wall-clock stamps
   before examining the current run's tokens. Only a sole current duration
   can certify a successful row. The option abstracts token recognition. *)
Definition completed_time (current : list (option nat)) : option nat :=
  match current with [Some n] => Some n | _ => None end.

Theorem completed_time_exact current n :
  completed_time current = Some n <-> current = [Some n].
Proof.
  destruct current as [|[t|] [|a rest]]; cbn; intuition congruence.
Qed.

Theorem historical_time_cannot_pass :
  local_row false false false
    (match completed_time [] with Some _ => true | None => false end) = LocalSkip.
Proof. reflexivity. Qed.

Print Assumptions completed_time_exact.
Print Assumptions historical_time_cannot_pass.

(* The launcher selects which runner the daemon discovers. Prepared mode
   requires a mount and must not reach the Nix-package checker. *)
Inductive checkout_mode := Prepared (has_mount : bool) | NixPackage.
Inductive checker_route := PreparedRunner | NixRunner.
Definition local_checker_route mode :=
  match mode with
  | Prepared true => Some PreparedRunner
  | Prepared false => None
  | NixPackage => Some NixRunner
  end.

Theorem prepared_route_exact has_mount :
  local_checker_route (Prepared has_mount) = Some PreparedRunner <-> has_mount = true.
Proof. destruct has_mount; simpl; intuition discriminate. Qed.

Theorem prepared_never_uses_nix has_mount :
  local_checker_route (Prepared has_mount) <> Some NixRunner.
Proof. destruct has_mount; discriminate. Qed.

Print Assumptions prepared_route_exact.
Print Assumptions prepared_never_uses_nix.

(* The launcher accepts an absolute executable and an existing mount input
   in explicit mode. A rejected selection cannot dispatch the PATH default. *)
Definition explicit_checker (mount executable : bool) (selected : nat) : option nat :=
  if mount && executable then Some selected else None.

Theorem explicit_checker_exact mount executable selected observed :
  explicit_checker mount executable selected = Some observed <->
    mount = true /\ executable = true /\ observed = selected.
Proof.
  destruct mount, executable; cbn;
    split; intro H; try discriminate; try (destruct H as [M [E _]]; discriminate).
  - inversion H; auto.
  - destruct H as [_ [_ ->]]. reflexivity.
Qed.

Print Assumptions explicit_checker_exact.

(* The local CLI has one result slot per row. An omitted or unrecognized
   line has no verdict. Among observed attempts, keep the strongest refusal. *)
Definition local_severity v := match v with
  | LocalPass => 0 | LocalSkip => 1 | LocalDiff => 2 | LocalFail => 3
  end.
Definition local_worse a b :=
  if local_severity a <=? local_severity b then b else a.

Fixpoint repeated_local_verdict attempts : option local_outcome :=
  match attempts with
  | [] => None
  | next :: rest =>
      Some (match repeated_local_verdict rest with
            | None => next | Some later => local_worse next later
            end)
  end.

Lemma local_worse_pass a b : local_worse a b = LocalPass <->
  a = LocalPass /\ b = LocalPass.
Proof. destruct a, b; simpl; intuition discriminate. Qed.

Theorem local_repeated_pass_exact attempts :
  repeated_local_verdict attempts = Some LocalPass <->
  attempts <> [] /\ Forall (eq LocalPass) attempts.
Proof.
  induction attempts as [|a rest IH]; simpl.
  - intuition discriminate.
  - destruct (repeated_local_verdict rest) as [b|] eqn:R.
    + split.
      * intros [= E]. apply local_worse_pass in E as [-> ->].
        destruct (proj1 IH eq_refl) as [_ All]. split; [discriminate|auto].
      * intros [_ All]. inversion All as [|? ? Head Tail]; subst a.
        assert (Nonempty : rest <> []) by (intros ->; discriminate).
        pose proof (proj2 IH (conj Nonempty Tail)) as Same.
        now injection Same as ->.
    + assert (rest = []) by (destruct rest; [reflexivity|discriminate]).
      subst rest. split.
      * intros [= ->]. split; [discriminate|auto].
      * intros [_ All]. inversion All; congruence.
Qed.

Theorem local_failure_survives_repeat attempts :
  In LocalFail attempts -> repeated_local_verdict attempts = Some LocalFail.
Proof.
  induction attempts as [|a rest IH]; simpl; [tauto|].
  intros [->|Later].
  - destruct (repeated_local_verdict rest) as [[]|]; reflexivity.
  - rewrite (IH Later). destruct a; reflexivity.
Qed.

Print Assumptions local_repeated_pass_exact.
Print Assumptions local_failure_survives_repeat.

(* Replaying a report uses the effective VM deadline as an explicit
   argument, even when the first launch expanded its default deadline. *)
Definition fuse_vm_deadline (explicit : option nat) (configured minimum : nat) :=
  match explicit with Some limit => limit | None => Nat.max configured minimum end.

Theorem fuse_report_replays_effective_deadline explicit configured minimum ambient next_minimum :
  let effective := fuse_vm_deadline explicit configured minimum in
  fuse_vm_deadline (Some effective) ambient next_minimum = effective.
Proof. reflexivity. Qed.

Print Assumptions fuse_report_replays_effective_deadline.

(* The serial parser supplies a row only for an exact start line. Ignore
   other lines and starts outside this run's request. The input is in
   reverse serial order so the first accepted start is the latest one. *)
Fixpoint timeout_start requested (newest_first : list (option nat)) : option nat :=
  match newest_first with
  | [] => None
  | Some row :: rest =>
      if existsb (Nat.eqb row) requested then Some row else timeout_start requested rest
  | None :: rest => timeout_start requested rest
  end.

Lemma timeout_start_is_requested requested lines row :
  timeout_start requested lines = Some row ->
  In row requested /\ In (Some row) lines.
Proof.
  induction lines as [|[started|] rest IH]; simpl; [discriminate| |].
  - destruct (existsb (Nat.eqb started) requested) eqn:E.
    + intros [= <-]. split; [|now left].
      apply existsb_exists in E as [other [Hin Eq]]. apply Nat.eqb_eq in Eq. now subst.
    + intro H. apply IH in H. intuition.
  - intro H. apply IH in H. intuition.
Qed.

Definition timeout_failure requested lines rows : option nat :=
  match timeout_start requested lines with
  | Some row => match reported row rows with None => Some row | Some _ => None end
  | None => None
  end.

Theorem timeout_failure_needs_latest_requested_start requested lines rows row :
  timeout_failure requested lines rows = Some row <->
  timeout_start requested lines = Some row /\ reported row rows = None.
Proof.
  unfold timeout_failure. destruct (timeout_start requested lines) as [started|]; [|intuition discriminate].
  destruct (reported started rows) eqn:R.
  - split; [discriminate|]. intros [[= <-] H]. congruence.
  - split; intros H; [injection H as <-; auto | destruct H as [[= ->] _]; reflexivity].
Qed.

Theorem timeout_ignores_newest_ordinary_line requested lines rows :
  timeout_failure requested (None :: lines) rows = timeout_failure requested lines rows.
Proof. reflexivity. Qed.

Theorem timeout_ignores_newest_unrequested_start requested lines rows started :
  ~ In started requested ->
  timeout_failure requested (Some started :: lines) rows = timeout_failure requested lines rows.
Proof.
  intros H. unfold timeout_failure. cbn [timeout_start].
  destruct (existsb (Nat.eqb started) requested) eqn:E; [|reflexivity].
  apply existsb_exists in E as [other [Hin Eq]]. apply Nat.eqb_eq in Eq. now subst.
Qed.

Print Assumptions timeout_start_is_requested.
Print Assumptions timeout_failure_needs_latest_requested_start.
Print Assumptions timeout_ignores_newest_ordinary_line.
Print Assumptions timeout_ignores_newest_unrequested_start.

(* Names are compared after selecting the basename and folding ASCII case.
   Reserve the whole sidecar namespace, even if this run omits diagnostics. *)
Definition fuse_report_output_available primary core diagnostics :=
  negb (existsb (Nat.eqb primary) (core ++ diagnostics)).

Theorem fuse_report_output_excludes_all_sidecars primary core diagnostics :
  fuse_report_output_available primary core diagnostics = true <->
  ~ In primary (core ++ diagnostics).
Proof.
  unfold fuse_report_output_available. rewrite negb_true_iff.
  split.
  - intros NoMatch Collision.
    assert (Match : existsb (Nat.eqb primary) (core ++ diagnostics) = true).
    { apply existsb_exists. exists primary. now rewrite Nat.eqb_refl. }
    congruence.
  - intros NoCollision. destruct (existsb (Nat.eqb primary) (core ++ diagnostics)) eqn:Match;
      [|reflexivity].
    apply existsb_exists in Match as [name [InNames Eq]].
    apply Nat.eqb_eq in Eq. subst. contradiction.
Qed.

Print Assumptions fuse_report_output_excludes_all_sidecars.

(* The launcher checks ASCII digits before dropping their leading zeros.
   Model the decimal value consumed by the deadline, guest and JSON. *)
Fixpoint canonical_setting_digits digits :=
  match digits with
  | 0 :: rest => canonical_setting_digits rest
  | _ => digits
  end.

Definition decimal_setting_value (digits : list nat) :=
  fold_left (fun total digit => 10 * total + digit) digits 0.

Theorem canonical_setting_preserves_decimal_value digits :
  decimal_setting_value (canonical_setting_digits digits) = decimal_setting_value digits.
Proof.
  induction digits as [|[|first] rest IH]; simpl; auto.
Qed.

Theorem canonical_setting_starts_nonzero digits :
  decimal_setting_value digits > 0 ->
  exists first rest, canonical_setting_digits digits = S first :: rest.
Proof.
  induction digits as [|[|first] rest IH]; simpl.
  - intros Positive. inversion Positive.
  - exact IH.
  - intros _. eauto.
Qed.

Print Assumptions canonical_setting_preserves_decimal_value.
Print Assumptions canonical_setting_starts_nonzero.

(* Subtract the accumulated budget and per-row overhead from the shell
   limit before adding a positive row timeout. *)
Definition fuse_budget_add limit accumulated overhead row :=
  if row <=? limit - accumulated - overhead
  then Some (accumulated + row + overhead)
  else None.

Theorem fuse_budget_add_exact_or_refused limit accumulated overhead row :
  row > 0 ->
  (fuse_budget_add limit accumulated overhead row = Some (accumulated + row + overhead)
    <-> accumulated + row + overhead <= limit) /\
  (fuse_budget_add limit accumulated overhead row = None
    <-> limit < accumulated + row + overhead).
Proof.
  intros Positive. unfold fuse_budget_add.
  destruct (row <=? limit - accumulated - overhead) eqn:Bound.
  - apply Nat.leb_le in Bound. split; split; try reflexivity; try discriminate; lia.
  - apply Nat.leb_gt in Bound. split; split; try reflexivity; try discriminate; lia.
Qed.

(* With a positive timeout, a clock earlier than the start has not reached
   it. Using elapsed time avoids constructing an absolute deadline. *)
Theorem fuse_elapsed_timeout_matches_deadline started now budget :
  budget > 0 -> (budget <= now - started <-> started + budget <= now).
Proof. lia. Qed.

Print Assumptions fuse_budget_add_exact_or_refused.
Print Assumptions fuse_elapsed_timeout_matches_deadline.

(* Reject directory destinations before launch. The primary write has one
   exact destination; if it is now a directory, it yields no receipt. *)
Definition fuse_output_path_admitted has_filename observed_directory :=
  has_filename && negb observed_directory.

Definition fuse_primary_receipt (requested : nat) (is_directory write_ok : bool) :=
  if is_directory then None else if write_ok then Some requested else None.

Theorem fuse_directory_output_refused has_filename requested write_ok :
  fuse_output_path_admitted has_filename true = false /\
  fuse_primary_receipt requested true write_ok = None.
Proof. destruct has_filename; split; reflexivity. Qed.

Theorem fuse_primary_receipt_names_exact_file requested is_directory write_ok published :
  fuse_primary_receipt requested is_directory write_ok = Some published ->
  published = requested /\ is_directory = false /\ write_ok = true.
Proof. destruct is_directory, write_ok; cbn; intuition congruence. Qed.

Print Assumptions fuse_directory_output_refused.
Print Assumptions fuse_primary_receipt_names_exact_file.

(* Parsing consumes a timeout operand only when the operand exists. A
   present operand still has to pass the existing decimal validator. *)
Definition fuse_parse_timeout (args : list nat) : option (nat * list nat) :=
  match args with
  | [] => None
  | value :: rest => Some (value, rest)
  end.

Theorem fuse_missing_timeout_cannot_reach_preflight :
  fuse_parse_timeout [] = None.
Proof. reflexivity. Qed.

Theorem fuse_timeout_consumes_only_its_operand value rest :
  fuse_parse_timeout (value :: rest) = Some (value, rest).
Proof. reflexivity. Qed.

Print Assumptions fuse_missing_timeout_cannot_reach_preflight.
Print Assumptions fuse_timeout_consumes_only_its_operand.

(* Publishing the requested report is a separate host outcome. It may
   block an otherwise passing run, but cannot create or hide a row failure. *)
Definition fuse_exit_after_publication (failed blocked : nat) publication_ok :=
  if 0 <? failed then 1
  else if publication_ok && (blocked =? 0) then 0 else 2.

Theorem fuse_publication_preserves_row_failure failed blocked publication_ok :
  fuse_exit_after_publication failed blocked publication_ok = 1 <-> failed > 0.
Proof. destruct failed, blocked, publication_ok; cbn; lia. Qed.

Theorem fuse_incomplete_publication_cannot_pass failed blocked :
  fuse_exit_after_publication failed blocked false = (if 0 <? failed then 1 else 2).
Proof. now destruct failed. Qed.

Print Assumptions fuse_publication_preserves_row_failure.
Print Assumptions fuse_incomplete_publication_cannot_pass.
