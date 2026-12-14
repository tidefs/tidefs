(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith Bool List Lia.
Import ListNotations.

(* Stable identities, abstracting authenticated roots and inode births. *)
Record Anchor := {
  root_id : nat;
  inode_birth : nat;
  base_version : nat;
  target_version : nat
}.
Definition anchor_eq (a b : Anchor) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Record Entry := {
  base : Anchor;
  slot : nat;
  old_eof : nat;
  new_eof : nat;
  stamp : nat;
  payload : list nat;
  raw_charge : nat;
  next_drain_charge : nat
}.
Definition entry_eq (a b : Entry) : {a = b} + {a <> b}.
Proof. decide equality; try apply Nat.eq_dec; try apply anchor_eq.
  apply list_eq_dec, Nat.eq_dec. Defined.

Record Budget := {
  max_entries : nat;
  max_call : nat;
  logical_room : nat;
  recovery_room : nat
}.

Record Projection := {
  count : nat;
  contents : list nat;
  mtime_ctime : nat;
  extra_used : nat;
  spent_raw : nat;
  drain : nat
}.
Definition empty (t : nat) : Projection :=
  {| count := 0; contents := []; mtime_ctime := t; extra_used := 0;
     spent_raw := 0; drain := 0 |}.

Definition update (p : Projection) (e : Entry) : Projection :=
  {| count := S (count p); contents := contents p ++ payload e;
     mtime_ctime := stamp e; extra_used := extra_used p + length (payload e);
     spent_raw := spent_raw p + raw_charge e; drain := next_drain_charge e |}.

(* raw_charge includes actual charged frames; next_drain_charge is a quote
   for folding the whole successor. Sound quotation and authenticated bytes
   are premises of the caller, not consequences of these arithmetic tests. *)
Definition step (a : Anchor) (b : Budget) (p : Projection) (e : Entry)
  : option Projection :=
  if anchor_eq a (base e) then
    if (slot e =? count p) && (old_eof e =? length (contents p)) &&
       (new_eof e =? old_eof e + length (payload e)) &&
       (mtime_ctime p <=? stamp e) && (0 <? length (payload e)) &&
       (length (payload e) <=? max_call b) && (count p <? max_entries b) &&
       (extra_used p + length (payload e) <=? logical_room b) &&
       (spent_raw p + raw_charge e + next_drain_charge e <=? recovery_room b)
    then Some (update p e) else None
  else None.

Theorem admitted_step a b p e q : step a b p e = Some q ->
  base e = a /\ slot e = count p /\ old_eof e = length (contents p) /\
  new_eof e = length (contents q) /\ mtime_ctime p <= mtime_ctime q /\
  q = update p e /\ extra_used q <= logical_room b /\
  spent_raw q + drain q <= recovery_room b.
Proof.
  unfold step. destruct (anchor_eq a (base e)) as [Same|]; try discriminate.
  destruct (_ && _ && _ && _ && _ && _ && _ && _ && _) eqn:E; try discriminate.
  repeat rewrite andb_true_iff in E. destruct E as [[[[[[[[A B] C] D] E] F] G] H] I].
  apply Nat.eqb_eq in A, B, C. apply Nat.leb_le in D, H, I.
  intros U. injection U as <-. cbn [update contents mtime_ctime extra_used spent_raw drain].
  rewrite app_length. repeat split; congruence.
Qed.

Fixpoint project_from a b p entries : option Projection :=
  match entries with
  | [] => Some p
  | e :: tail =>
      match step a b p e with
      | Some q => project_from a b q tail
      | None => None
      end
  end.
Definition project a b t := project_from a b (empty t).

Theorem one_charge_per_byte a b p entries q :
  extra_used p = length (contents p) -> project_from a b p entries = Some q ->
  extra_used q = length (contents q).
Proof.
  revert p. induction entries as [|e es IH]; cbn; intros p P Q.
  - now injection Q as <-.
  - destruct (step a b p e) as [next|] eqn:E; try discriminate.
    apply IH with (p := next); [|exact Q].
    apply admitted_step in E as [_ [_ [_ [_ [_ [-> _]]]]]].
    cbn [update contents mtime_ctime extra_used spent_raw drain]. now rewrite app_length, P.
Qed.

Theorem same_fold_preserves_byte_order a b p entries q :
  project_from a b p entries = Some q ->
  contents q = contents p ++ concat (map payload entries).
Proof.
  revert p. induction entries as [|e es IH]; cbn; intros p Q.
  - injection Q as <-. now rewrite app_nil_r.
  - destruct (step a b p e) as [next|] eqn:E; try discriminate.
    apply IH in Q. apply admitted_step in E as [_ [_ [_ [_ [_ [-> _]]]]]].
    cbn [update contents mtime_ctime extra_used spent_raw drain] in Q. now rewrite Q, app_assoc.
Qed.

Theorem drain_is_funded_before_each_accept a b p e q :
  step a b p e = Some q ->
  spent_raw p + raw_charge e + next_drain_charge e <= recovery_room b.
Proof.
  intro H. apply admitted_step in H as [_ [_ [_ [_ [_ [-> [_ F]]]]]]]. exact F.
Qed.

(* Selected is an authenticated complete prefix; Damaged includes failed
   decoding or missing dependencies. Unselected means absence was checked. *)
Inductive Head := Unselected | Damaged | Selected (prefix : list Entry).
Inductive Root := Before (anchor : Anchor) | Folded (anchor : Anchor)
  (covered : list Entry) (state : Projection).
Definition same_entries := list_eq_dec entry_eq.

Definition observe a b t root head : option Projection :=
  match root, head with
  | Before old, Unselected => if anchor_eq a old then Some (empty t) else None
  | Before old, Selected live => if anchor_eq a old then project a b t live else None
  | Folded old covered state, Unselected =>
      if anchor_eq a old then Some state else None
  | Folded old covered state, Selected live =>
      if anchor_eq a old then if same_entries live covered then Some state else None else None
  | _, Damaged => None
  end.

Inductive FoldStep := Prepared | Published | Retired.
Definition fold_state a es view progress : Root * Head :=
  match progress with
  | Prepared => (Before a, Selected es)
  | Published => (Folded a es view, Selected es)
  | Retired => (Folded a es view, Unselected)
  end.

Theorem covered_selection_does_not_apply_charge_twice a b t es view progress :
  project a b t es = Some view ->
  let '(root, head) := fold_state a es view progress in observe a b t root head = Some view.
Proof.
  intro Fold. destruct progress; cbn [fold_state observe];
    destruct (anchor_eq a a); try contradiction; try assumption;
    try destruct (same_entries es es); congruence.
Qed.

Theorem equal_length_is_not_coverage a b t es different view :
  es <> different -> observe a b t (Folded a different view) (Selected es) = None.
Proof. intro H. cbn [observe]. destruct (anchor_eq a a), (same_entries es different); congruence. Qed.

Theorem damaged_selected_prefix_never_looks_empty a b t root :
  observe a b t root Damaged = None.
Proof. destruct root; reflexivity. Qed.

(* Retirement is conditioned on a lease over the exact observed head and
   selected root, not merely a remembered generation or a prefix length. *)
Definition retire a root head : option Head :=
  match root, head with
  | Folded old covered _, Selected live =>
      if anchor_eq a old then if same_entries live covered then Some Unselected else None else None
  | _, _ => None
  end.

Theorem no_retire_a_newer_head a es next q :
  retire a (Folded a es q) (Selected (es ++ [next])) = None.
Proof.
  cbn [retire]. destruct (anchor_eq a a); [|contradiction].
  destruct (same_entries (es ++ [next]) es) as [E|]; auto.
  apply (f_equal (@length Entry)) in E. rewrite app_length in E. cbn in E. lia.
Qed.

Lemma project_append a b p es suffix :
  project_from a b p (es ++ suffix) =
  match project_from a b p es with
  | Some q => project_from a b q suffix
  | None => None
  end.
Proof.
  revert p. induction es as [|e es IH]; cbn; intros p; auto.
  now destruct (step a b p e).
Qed.

Definition select_attempt (previous staged : list Entry) (sealed : bool) : Head :=
  Selected (if sealed then previous ++ staged else previous).

Theorem unselected_attempt_does_not_change_acknowledged_view a b t es staged q :
  project a b t es = Some q ->
  observe a b t (Before a) (select_attempt es staged false) = Some q.
Proof.
  intro Q. cbn [select_attempt observe]. destruct (anchor_eq a a); congruence.
Qed.

Theorem selecting_one_more_checks_it_against_the_acknowledged_view a b t es next q :
  project a b t es = Some q ->
  observe a b t (Before a) (select_attempt es [next] true) = step a b q next.
Proof.
  intro Q. cbn [select_attempt observe]. destruct (anchor_eq a a); [|contradiction].
  unfold project in *. rewrite project_append, Q. cbn.
  now destruct (step a b q next).
Qed.

Definition fixture_anchor := {| root_id := 9; inode_birth := 27; base_version := 2; target_version := 10 |}.
Definition fixture_budget room := {| max_entries := 3; max_call := 4; logical_room := 9; recovery_room := room |}.
Definition fixture_entry n lo hi time data price :=
  {| base := fixture_anchor; slot := n; old_eof := lo; new_eof := hi;
     stamp := time; payload := data; raw_charge := 2; next_drain_charge := price |}.
Definition first := fixture_entry 0 0 4 51 [1;2;3;4] 8.
Definition second := fixture_entry 1 4 8 52 [5;6;7;8] 10.
Definition last_short := fixture_entry 2 8 9 53 [9] 12.
Example three_appends_charge_only_the_short_payload :
  project fixture_anchor (fixture_budget 18) 50 [first;second;last_short] =
  Some {| count := 3; contents := [1;2;3;4;5;6;7;8;9]; mtime_ctime := 53;
          extra_used := 9; spent_raw := 6; drain := 12 |}.
Proof. reflexivity. Qed.
Example one_missing_unit_of_drain_refuses_third_entry :
  project fixture_anchor (fixture_budget 17) 50 [first;second;last_short] = None /\
  exists exact_two, project fixture_anchor (fixture_budget 17) 50 [first;second] = Some exact_two.
Proof. split; [reflexivity|eexists; reflexivity]. Qed.
Example duplicate_missing_or_wrong_eof_refuses_whole_prefix :
  project fixture_anchor (fixture_budget 18) 50 [first;first] = None /\
  project fixture_anchor (fixture_budget 18) 50 [first;last_short] = None /\
  project fixture_anchor (fixture_budget 18) 50
    [first;fixture_entry 1 3 7 52 [5;6;7;8] 10] = None.
Proof. repeat split; reflexivity. Qed.

Print Assumptions admitted_step.
Print Assumptions one_charge_per_byte.
Print Assumptions same_fold_preserves_byte_order.
Print Assumptions drain_is_funded_before_each_accept.
Print Assumptions covered_selection_does_not_apply_charge_twice.
Print Assumptions equal_length_is_not_coverage.
Print Assumptions damaged_selected_prefix_never_looks_empty.
Print Assumptions three_appends_charge_only_the_short_payload.
Print Assumptions one_missing_unit_of_drain_refuses_third_entry.
Print Assumptions duplicate_missing_or_wrong_eof_refuses_whole_prefix.
Print Assumptions no_retire_a_newer_head.
Print Assumptions unselected_attempt_does_not_change_acknowledged_view.
Print Assumptions selecting_one_more_checks_it_against_the_acknowledged_view.
