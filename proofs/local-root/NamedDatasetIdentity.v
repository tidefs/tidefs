(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia List.

(* One Pool's serialized administrative root history. A creation allocates the
   next durable generation with the catalog entry. Rename and destroy keep
   advancing the Pool generation. Bounds and exact recovery of the selected
   root are adapter premises. No retired-id table is needed for this namespace. *)
Definition named_id (pool_namespace predecessor : nat) :=
  (pool_namespace, S predecessor).

Theorem newer_creation_cannot_reuse_id pool old next :
  old < next -> named_id pool old <> named_id pool next.
Proof. unfold named_id; intros H E; injection E; lia. Qed.

Definition recover_generation (predecessor : nat) (selected : bool) :=
  if selected then S predecessor else predecessor.

Theorem selected_create_cannot_reuse_id_on_retry pool previous :
  named_id pool previous <> named_id pool (recover_generation previous true).
Proof. apply newer_creation_cannot_reuse_id; simpl; lia. Qed.

Theorem no_named_id_is_reserved_root pool previous :
  named_id pool previous <> (0, 0).
Proof. discriminate. Qed.

(* The explicit root path is a separate choice, made under the same Pool
   claim before publishing the entry and its first signed filesystem root. *)
Definition offline_filesystem_create_id pool previous
    (root_path authenticated raw_slots : bool) :=
  if root_path then
    if andb authenticated (negb raw_slots) then Some (0, 0) else None
  else Some (named_id pool previous).

Theorem offline_create_uses_reserved_id_only_for_admitted_root pool previous
    root_path authenticated raw_slots :
  offline_filesystem_create_id pool previous root_path authenticated raw_slots = Some (0, 0) <->
  root_path = true /\ authenticated = true /\ raw_slots = false.
Proof. destruct root_path, authenticated, raw_slots; cbn; intuition discriminate. Qed.

Print Assumptions newer_creation_cannot_reuse_id.
Print Assumptions selected_create_cannot_reuse_id_on_retry.
Print Assumptions no_named_id_is_reserved_root.
Print Assumptions offline_create_uses_reserved_id_only_for_admitted_root.

(* Mount admission validates an existing catalog binding; it does not
   replace an invalid ID with the reserved one. *)
Definition mount_filesystem_id (root_path : bool) (selected : nat * nat) :=
  if root_path then
    match selected with (0, 0) => Some selected | _ => None end
  else Some selected.

Theorem root_mount_requires_reserved_identity selected :
  mount_filesystem_id true selected = Some selected <-> selected = (0, 0).
Proof. destruct selected as [[|a] [|b]]; cbn; intuition discriminate. Qed.

Print Assumptions root_mount_requires_reserved_identity.

(* The selected root commits both catalog and typed references. Denote the
   exact path lookup by [name], and the join by stable identity by [root].
   [visible] abstracts the active volume predicate in this committed catalog. *)
Section ExportLookup.
  Context {path bytes : Type}.
  Variable name : path -> option nat.
  Variable visible : nat -> bool.
  Variable root : nat -> option (nat * bytes).

  Definition resolve (requested : path) : option (nat * bytes) :=
    match name requested with
    | Some id =>
        if visible id then
          match root id with
          | Some (2, record) => Some (id, record)
          | _ => None
          end
        else None
    | None => None
    end.

  Theorem named_volume_uses_exact_typed_reference requested id record :
    resolve requested = Some (id, record) ->
    name requested = Some id /\ visible id = true /\ root id = Some (2, record).
  Proof.
    unfold resolve. destruct (name requested) as [n|]; [|discriminate].
    destruct (visible n) eqn:V; [|discriminate].
    destruct (root n) as [[tag r]|] eqn:R; [|discriminate].
    destruct tag as [|[|[|tag]]]; try discriminate.
    intro H. inversion H; subst. auto.
  Qed.
End ExportLookup.

Print Assumptions named_volume_uses_exact_typed_reference.

Module LostReply.
(* Two distinct invocations in one Pool may request the same path, kind,
   properties and geometry. Both can resolve the same birth policy. *)
Record request := Create { invocation : nat; intent : nat }.
Definition state pool prior (binding : nat) r :=
  (named_id pool prior, intent r, binding).

(* Even giving the checker the full original intent and resolved binding
   cannot distinguish A selected from A abandoned followed by B selected. *)
Theorem state_cannot_name_winner pool prior binding args :
  let a := Create 0 args in
  let b := Create 1 args in
  ~ exists won : request -> (nat * nat * nat * nat) -> bool,
      won a (state pool prior binding a) = true /\
      won a (state pool (recover_generation prior false) binding b) = false.
Proof.
  cbn zeta. intros [won [A B]].
  unfold state, recover_generation in A, B. cbn in A, B. congruence.
Qed.

(* The adapter supplies a verified birth from the selected catalog and
   its typed root, never a prepared record or a current policy guess.
   The binding includes the selected identity and the birth policy. *)
Section Evidence.
Context {Binding : Type}.
Variable stamp : request -> nat.
Definition observe (birth : option (request * Binding)) :=
  match birth with
  | Some (winner, value) => Some (stamp winner, value)
  | None => None
  end.
Definition confirm wanted (evidence : option (nat * Binding)) :=
  match evidence with
  | Some (tag, value) => if Nat.eqb (stamp wanted) tag then Some value else None
  | None => None
  end.

(* No evidence means unknown, not proof of failure. Distinct stamps
   are a premise on actual attempts, not a proof about a digest. *)
Theorem confirm_exact wanted birth value :
  (forall other result, birth = Some (other, result) ->
     stamp wanted = stamp other -> wanted = other) ->
  (confirm wanted (observe birth) = Some value <-> birth = Some (wanted, value)).
Proof.
  destruct birth as [[other result]|]; cbn; intro distinct.
  - destruct (Nat.eqb_spec (stamp wanted) (stamp other)) as [E|E].
    + rewrite (distinct other result eq_refl E). split; congruence.
    + split; [discriminate|]. intro H. inversion H; subst. contradiction.
  - split; discriminate.
Qed.
End Evidence.
Print Assumptions state_cannot_name_winner.
Print Assumptions confirm_exact.
End LostReply.

Module PlacementIntent.
Import ListNotations.

(* The adapter classifies original fields before any map insertion. A
   number stands for a validated layout, not a count of physical copies. *)
Inductive field := Other | Broken | Value (layout : nat).
Inductive intent := Omitted | Explicit (layout : nat) | Refuse.

(* Reference decision: keep every reserved occurrence, including errors. *)
Fixpoint occurrences (fields : list field) : list (option nat) :=
  match fields with
  | [] => []
  | Other :: rest => occurrences rest
  | Broken :: rest => None :: occurrences rest
  | Value p :: rest => Some p :: occurrences rest
  end.
Definition decide (seen : list (option nat)) :=
  match seen with
  | [] => Omitted
  | [Some p] => Explicit p
  | _ => Refuse
  end.

(* Streaming implementation need only retain the first layout or a refusal. *)
Definition step state f :=
  match state, f with
  | _, Other => state
  | Omitted, Value p => Explicit p
  | _, _ => Refuse
  end.
Lemma step_exact seen f :
  step (decide seen) f = decide (seen ++ occurrences [f]).
Proof. destruct seen as [|[p|] [|x xs]], f; reflexivity. Qed.

Theorem scan_exact fields seen :
  fold_left step fields (decide seen) = decide (seen ++ occurrences fields).
Proof.
  revert seen. induction fields as [|f rest IH]; intro seen.
  - now rewrite app_nil_r.
  - cbn [fold_left].
    rewrite step_exact, IH, <- app_assoc. destruct f; reflexivity.
Qed.

(* Before typed placement is available, both an explicit request and a
   broken field stop create. No need to parse the layout or the suffix. *)
Fixpoint allow_unbound_create (fields : list field) : bool :=
  match fields with
  | [] => true
  | Other :: rest => allow_unbound_create rest
  | _ => false
  end.

Theorem only_omission fields :
  allow_unbound_create fields = true <-> fold_left step fields Omitted = Omitted.
Proof.
  change Omitted with (decide []).
  rewrite scan_exact. cbn [app].
  induction fields as [|[| |p] rest IH]; cbn [allow_unbound_create occurrences].
  - easy.
  - exact IH.
  - split; discriminate.
  - destruct (occurrences rest); split; discriminate.
Qed.
Print Assumptions only_omission.

(* Even a correct parser of the surviving value cannot validate the
   original request after dropping a bare key or overwriting duplicates. *)
Definition remember (prior : option nat) f :=
  match f with Value p => Some p | _ => prior end.
Theorem map_cannot_recover_intent :
  ~ exists recover : option nat -> intent, forall fields,
      recover (fold_left remember fields None) = decide (occurrences fields).
Proof.
  intros [recover H]. pose proof (H []). specialize (H [Broken]).
  cbn in *. congruence.
Qed.
Example repeated_value p :
  fold_left remember [Value p; Value p] None = fold_left remember [Value p] None /\
  fold_left step [Value p; Value p] Omitted = Refuse /\
  fold_left step [Value p] Omitted = Explicit p.
Proof. repeat split; reflexivity. Qed.

Print Assumptions scan_exact.
Print Assumptions map_cannot_recover_intent.
End PlacementIntent.

Module DestinationParent.
Import PlacementIntent.

(* Before policy bindings exist, a bare name has no namespace parent.
   It still inspects the reserved root row if present. A failed lookup
   is distinct from verified absence. A nested name always needs a row. *)
Inductive row := Absent | Invalid | Active (id : nat) (fields : list field).
Inductive result := Reject | Top | Nested (id : nat).
Definition check (nested : bool) (selected : row) :=
  match selected with
  | Absent => if nested then Reject else Top
  | Invalid => Reject
  | Active id fields =>
      if allow_unbound_create fields then (if nested then Nested id else Top)
      else Reject
  end.

Definition eligible (nested : bool) (selected : row) :=
  match selected with
  | Absent => nested = false
  | Invalid => False
  | Active _ fields => fold_left step fields Omitted = Omitted
  end.

Theorem check_exact nested selected :
  check nested selected <> Reject <-> eligible nested selected.
Proof.
  destruct selected as [| |id fields]; cbn [check eligible].
  - destruct nested; intuition discriminate.
  - intuition.
  - rewrite <- only_omission. destruct nested, (allow_unbound_create fields);
      intuition discriminate.
Qed.

(* Namespace equality alone is insufficient: require success twice. *)
Theorem recheck nested first last :
  (check nested first <> Reject /\ check nested first = check nested last) <->
  (eligible nested first /\ eligible nested last /\
    (if nested then match first, last with
                    | Active i _, Active j _ => i = j
                    | _, _ => False end else True)).
Proof.
  rewrite <- !check_exact.
  destruct nested, first, last; cbn [check];
    repeat match goal with
    | |- context [allow_unbound_create ?xs] => destruct (allow_unbound_create xs)
    end; intuition congruence.
Qed.
Print Assumptions check_exact.
Print Assumptions recheck.
End DestinationParent.

Module RootPlacement.
Import ListNotations.

(* One verified definition for the reserved ID in one Pool. Deferred has
   neither a catalog path nor a semantic root; Live has the exact pair.
   An invalid selection never enters this machine. A ticket is only the
   source of a copy, not permission to publish at a particular name. *)
Record binding := Bind { revision : nat; layout : nat }.
Inductive state := Deferred (b : binding) | Live (b : binding).
Inductive path := Top | UnderRoot.
Definition source p s :=
  match s, p with
  | Deferred _, UnderRoot => None
  | Deferred b, Top | Live b, _ => Some b
  end.

(* Only selected transitions. Keep covers unrelated work and a refusal
   known not to have selected anything. Fresh counts explicit activation
   as well as a completed policy change. No rollback of confirmed history. *)
Inductive event := Keep | Activate | Fresh (value : nat).
Definition advance s e :=
  match s, e with
  | _, Keep => Some s
  | Deferred b, Activate => Some (Live b)
  | Live _, Activate => None
  | Deferred b, Fresh v | Live b, Fresh v => Some (Live (Bind (S (revision b)) v))
  end.
Fixpoint run s events :=
  match events with
  | [] => Some s
  | e :: rest => match advance s e with Some t => run t rest | None => None end
  end.
Definition changes e := match e with Fresh _ => true | _ => false end.

Lemma one p s b e t :
  source p s = Some b -> advance s e = Some t ->
  exists c, source p t = Some c /\
    (if changes e then revision c = S (revision b) else c = b).
Proof.
  destruct p, s, e; cbn; intros H E; try discriminate;
    inversion H; inversion E; subst; eexists; split; reflexivity.
Qed.

(* No intervening mount or sibling write alone invalidates a successful
   source lookup. Even a change back to the same layout does. *)
Theorem recheck_exact p s b events t :
  source p s = Some b -> run s events = Some t ->
  (source p t = Some b <-> filter changes events = []).
Proof.
  assert (H : forall start ticket, source p start = Some ticket ->
      run start events = Some t ->
      exists final, source p t = Some final /\
        revision final = revision ticket + length (filter changes events) /\
        (filter changes events = [] -> final = ticket)).
  { induction events as [|e es IH]; intros start ticket A R; cbn in R.
    - inversion R; subst. exists ticket. cbn. auto with arith.
    - destruct (advance start e) as [next|] eqn:E; try discriminate.
      destruct (one _ _ _ _ _ A E) as [c [B C]].
      destruct (IH next c B R) as [d [D [L K]]].
      exists d. split; [exact D|]. cbn [filter].
      destruct (changes e); cbn in *.
      + split; [lia|discriminate].
      + subst c. auto. }
  intros A R. destruct (H s b A R) as [d [D [L K]]].
  rewrite D. split.
  - intro E. inversion E; subst. apply length_zero_iff_nil. lia.
  - intro E. now rewrite (K E).
Qed.

Example no_synthetic_parent b :
  source Top (Deferred b) = Some b /\ source UnderRoot (Deferred b) = None /\
  source UnderRoot (Live b) = Some b.
Proof. repeat split; reflexivity. Qed.

Print Assumptions recheck_exact.
End RootPlacement.
