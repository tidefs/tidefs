(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One Pool's outstanding optional charges across all primitive classes.
   PrimitiveWorkerTurnover models exact slot admission and settlement;
   NodeWorkerSlots models the host roster. Here an idle executor can move
   between callers but cannot release its charge on result delivery. *)
Record burst := Burst { busy : nat; cached : nat; joining : nat }.
Definition held b := busy b + cached b + joining b.
Definition finish others idle retiring :=
  match others with
  | 0 => Burst 0 0 (S idle + retiring)
  | S n => if Nat.leb (S n) idle then Burst (S n) idle (S retiring)
           else Burst (S n) (S idle) retiring
  end.

Theorem completion_preserves_all_charges n i r :
  held (finish n i r) = held (Burst (S n) i r).
Proof.
  destruct n as [|n]; unfold held, finish.
  - simpl; lia.
  - destruct (Nat.leb (S n) i); simpl; lia.
Qed.

Theorem quiet_lane_keeps_nothing_assignable i r :
  cached (finish 0 i r) = 0 /\ joining (finish 0 i r) = S i + r.
Proof. split; reflexivity. Qed.

Theorem reuse_needs_no_new_grant n i r :
  held (Burst (S n) i r) = held (Burst n (S i) r).
Proof. unfold held; simpl; lia. Qed.

Theorem aggregate_growth_preserves_headroom base other b width cap :
  base + other + held b + width < cap ->
  base + other + held (Burst (busy b + width) (cached b) (joining b)) + 1 <= cap.
Proof. unfold held; simpl; lia. Qed.

(* The roster grants CPU execution, not imported member descriptions.
   Fallback leaves the manifest's ordered verifier and its history policy
   in charge. A partial batch is never a successful verification. *)
Inductive scan_path := Strict | SharedCPU | HostedScrub.
Definition choose_scan (history cluster hosted roster admitted : bool) :=
  if history then Strict else
  if negb cluster && hosted then HostedScrub else
  if roster && admitted then SharedCPU else Strict.
Theorem cluster_never_gets_a_member_by_cpu_grant history hosted roster admitted :
  choose_scan history true hosted roster admitted <> HostedScrub.
Proof. destruct history, roster, admitted; discriminate. Qed.
Theorem historical_recovery_stays_strict cluster hosted roster admitted :
  choose_scan true cluster hosted roster admitted = Strict.
Proof. reflexivity. Qed.
Definition observation (activated exact : bool) (old : nat) :=
  if activated && exact then S old else old.
Theorem no_credit_for_refusal exact old : observation false exact old = old.
Proof. reflexivity. Qed.
Theorem incomplete_wave_returns_to_strict {A : Type} (strict : list A) (wave : option (list A)) :
  wave = None -> (match wave with Some rows => rows | None => strict end) = strict.
Proof. intros ->; reflexivity. Qed.

(* Attachment belongs to the Pool identity. Reading a clone or trying to
   attach again does not build another lane family or replace the roster.
   A failed open pins a disabled policy, rather than passing unbound work. *)
Inductive attachment := Absent | Broken | Bound (slots : nat).
Definition attach_once (current : option attachment) (opened : attachment) :=
  match current with Some pinned => Some pinned | None => Some opened end.
Lemma attachment_does_not_fork current opened :
  attach_once (Some current) opened = Some current.
Proof. reflexivity. Qed.

Definition primitive_limit pool host :=
  match pool, host with
  | Some n, Bound m => Nat.min (Nat.pred n) (Nat.pred m)
  | _, _ => 0
  end.
Lemma no_worker_without_roster pool :
  primitive_limit pool Absent = 0 /\ primitive_limit pool Broken = 0.
Proof. destruct pool; split; reflexivity. Qed.
Lemma gang_keeps_both_foreground_floors pool host width :
  0 < width -> width <= primitive_limit (Some pool) (Bound host) ->
  width + 1 <= pool /\ width + 1 <= host.
Proof.
  cbn. intros Positive Cap.
  pose proof (Nat.le_min_l (Nat.pred pool) (Nat.pred host)).
  pose proof (Nat.le_min_r (Nat.pred pool) (Nat.pred host)).
  destruct pool, host; simpl in *; lia.
Qed.

(* Unknown or expensive dispatch never authorizes speculative serial
   startup. A cold startup charge is not a measurement of a reused executor.
   Floors and join are independent of this performance decision. *)
Definition profitable active work handoff :=
  (1 <? active) && (Nat.max 50 (4 * handoff) <=? work).
Lemma isolated_work_does_not_spawn work handoff :
  profitable 1 work handoff = false.
Proof. reflexivity. Qed.

(* One optional warm gang per Pool. Returning work can move its paid
   width to the idle cell only after useful recurring work. Expiration,
   pressure or an incompatible offer moves the debit to joining, not free.
   Time bounds the dormant offer, not the execution of a borrowed job. *)
Module WarmGang.
Record bank := Bank { running : nat; idle : option nat; joining : nat }.
Definition idle_width b := match idle b with Some width => width | None => 0 end.
Definition paid b := running b + idle_width b + joining b.
Definition retire b := Bank (running b) None (idle_width b + joining b).
Definition can_reuse b now soft hard pressure requested :=
  match idle b with
  | None => false
  | Some n => (n =? requested) && (now <? soft) && (now <? hard) && negb pressure
  end.
Definition reuse b := Bank (running b + idle_width b) None (joining b).
Lemma retirement_keeps_debit_until_join b : paid (retire b) = paid b.
Proof. unfold paid, retire, idle_width. cbn. lia. Qed.
Lemma warm_offer_never_gets_a_second_charge b : paid (reuse b) = paid b.
Proof. unfold paid, reuse, idle_width. cbn. lia. Qed.
Lemma hard_expiry_prevents_reuse b now soft hard pressure requested :
  hard <= now -> can_reuse b now soft hard pressure requested = false.
Proof.
  intros E. apply Nat.ltb_ge in E. unfold can_reuse.
  destruct (idle b) as [n|]; [|reflexivity].
  now rewrite E, !andb_false_r.
Qed.
Lemma pressure_prevents_reuse b now soft hard requested :
  can_reuse b now soft hard true requested = false.
Proof. unfold can_reuse. destruct (idle b); [apply andb_false_r|reflexivity]. Qed.
End WarmGang.

(* Posted foreground demand includes the base port. It is not a debit:
   an admitted primitive still requires both resource grants. A terminal
   or abandonment removes the local observation, not provider custody. *)
Module PostedPressure.
Definition load (posted : bool) := if posted then 1 else 0.
Definition busy ordinary posted := ((0 <? ordinary) && (0 <? posted)) || (2 <=? posted).
Definition optional_run ordinary posted cooldown pool node :=
  negb (busy ordinary posted || cooldown) && pool && node.
Lemma posted_base_counts : load true = 1.
Proof. reflexivity. Qed.
Lemma posted_terminal_no_longer_counts : load false = 0.
Proof. reflexivity. Qed.
Lemma base_contention_defers ordinary posted cooldown pool node :
  2 <= posted -> optional_run ordinary posted cooldown pool node = false.
Proof. intros H. apply Nat.leb_le in H. unfold optional_run, busy.
  rewrite H, orb_true_r. reflexivity. Qed.
Lemma unrelated_ordinary_debit_does_not_disable_windows ordinary :
  busy ordinary 0 = false.
Proof. unfold busy. now destruct (0 <? ordinary). Qed.
Lemma quiet_is_not_an_admission ordinary posted cooldown pool node :
  optional_run ordinary posted cooldown pool node = true -> pool = true /\ node = true.
Proof. unfold optional_run. rewrite !andb_true_iff. tauto. Qed.

(* A nonblocking port request can ask the timed retiree to join, but
   the request itself cannot refund a live idle gang or claim that slot. *)
Definition requested_release (b : WarmGang.bank) := WarmGang.retire b.
Lemma asynchronous_request_keeps_debit b :
  WarmGang.paid (requested_release b) = WarmGang.paid b.
Proof. apply WarmGang.retirement_keeps_debit_until_join. Qed.
End PostedPressure.

(* Pinned new-file preparation has exactly one shape suitable for the
   ordered full-image gang. Disjoint/seeded edits still bind the same
   live Pool budget, but a worker already in the gang cannot borrow a
   second worker while its caller waits. *)
Module PinnedEncode.
Definition width (chunks pool node : nat) := Nat.min (chunks / 2) (Nat.min pool node).
Definition burst (fresh whole : bool) chunks pool node :=
  if andb fresh whole then width chunks pool node else 0.
Theorem no_nested_or_interleaved f w c p n :
  2 <= burst f w c p n -> f = true /\ w = true /\ 2 <= p /\ 2 <= n /\ 4 <= c.
Proof.
  unfold burst, width. destruct f, w; cbn [andb]; intro H; try lia.
  pose proof (Nat.le_min_l (c / 2) (Nat.min p n)).
  pose proof (Nat.le_min_r (c / 2) (Nat.min p n)).
  pose proof (Nat.le_min_l p n). pose proof (Nat.le_min_r p n).
  pose proof (Nat.div_mod c 2 ltac:(discriminate)).
  repeat split; try reflexivity; lia.
Qed.
Theorem ceiling f w c p n : burst f w c p n <= p /\ burst f w c p n <= n.
Proof.
  pose proof (Nat.le_min_r (c / 2) (Nat.min p n)).
  pose proof (Nat.le_min_l p n). pose proof (Nat.le_min_r p n).
  unfold burst, width. destruct f, w; cbn [andb]; lia.
Qed.
Print Assumptions no_nested_or_interleaved.
Print Assumptions ceiling.
End PinnedEncode.

(* An optional CPU loan changes where the current stage runs. It cannot
   choose a different transform, reorder stages, retry after a result or
   change which records bypass the stack. No assumption of invertibility
   or of successful authentication. *)
Module DeviceStack.
Inductive route := Inline | Loan.
Inductive stage := Encode | Seal | Open | Decode.
Definition operation (write : bool) :=
  if write then (Encode, Seal) else (Open, Decode).
Definition invoke {A : Type} (job : stage -> A -> option A)
  (where_ : route) (s : stage) (x : A) :=
  match where_ with Inline => job s x | Loan => job s x end.
Definition apply_stack {A : Type} (job : stage -> A -> option A)
  (strict write : bool) (first second : route) (x : A) :=
  if strict then Some x else
  let '(a,b) := operation write in
  match invoke job first a x with
  | Some y => invoke job second b y
  | None => None
  end.
Theorem scheduling_keeps_order_and_result {A : Type} job strict write r s (x : A) :
  apply_stack job strict write r s x = apply_stack job strict write Inline Inline x.
Proof. destruct write, r, s; reflexivity. Qed.
Theorem failed_open_never_reaches_decode {A : Type} job r s (x : A) :
  job Open x = None -> apply_stack job false false r s x = None.
Proof. intros H. destruct r; cbn; now rewrite H. Qed.
Theorem strict_bypasses_both {A : Type} job write r s (x : A) :
  apply_stack job true write r s x = Some x.
Proof. reflexivity. Qed.
Print Assumptions scheduling_keeps_order_and_result.
Print Assumptions failed_open_never_reaches_decode.
Print Assumptions strict_bypasses_both.
End DeviceStack.
