(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.
Require Import NativeReplace.

Section LinkedVictim.
  Context {K Data Allocation : Type}.
  Variable name_eq : forall a b : K, {a = b} + {a <> b}.
  Record view := {
    names : K -> option nat;
    links : nat;
    slots : Allocation;
    bytes : nat -> Data;
    handle : nat
  }.
  Definition stage old from to :=
    {| names := NativeReplace.replace name_eq (names old) from to;
       links := Nat.pred (links old); slots := slots old;
       bytes := bytes old; handle := handle old |}.
  Definition admit old from to source victim ready :=
    match names old from, names old to with
    | Some a, Some b =>
        if ready && (1 <? links old) && (a =? source) && (b =? victim) &&
           negb (source =? victim)
        then Some (stage old from to) else None
    | _, _ => None
    end.
  Definition select (visible : bool) (old : view) (prepared : option view) : view :=
    match visible, prepared with true, Some next => next | _, _ => old end.
  Definition write_held old data :=
    {| names := names old; links := links old; slots := slots old;
       bytes := fun i => if i =? handle old then data else bytes old i;
       handle := handle old |}.

  Theorem move_keeps_victim_live old from to alias source victim :
    from <> to -> alias <> from -> alias <> to ->
    names old from = Some source -> names old to = Some victim ->
    names old alias = Some victim -> handle old = victim ->
    source <> victim -> 1 < links old ->
    let next := select true old (admit old from to source victim true) in
    names next from = None /\ names next to = Some source /\
    names next alias = Some victim /\ S (links next) = links old /\
    0 < links next /\ slots next = slots old /\ bytes next = bytes old /\
    handle next = victim.
  Proof.
    intros Diff AliasFrom AliasTo From To Alias Held Distinct Links.
    unfold select, admit. rewrite From, To, !Nat.eqb_refl.
    rewrite (proj2 (Nat.ltb_lt _ _) Links), (proj2 (Nat.eqb_neq _ _) Distinct).
    cbn [andb negb stage names links slots bytes handle].
    destruct (replace_exact name_eq (names old) from to source victim Diff From To)
      as (A & B & Outside). rewrite A, B, Outside, Alias, Held by assumption.
    destruct (links old); simpl in *; repeat split; lia || reflexivity.
  Qed.

  Theorem next_held_write_is_durable_on_surviving_inode old from to source victim edited :
    handle old = victim -> source <> victim ->
    let next := stage old from to in
    let written := write_held next edited in
    bytes written victim = edited /\ bytes written source = bytes old source /\
    names written = names next /\ links written = links next /\ slots written = slots next.
  Proof.
    intros Held Distinct. cbn [write_held stage handle bytes names links slots].
    rewrite Held, Nat.eqb_refl, (proj2 (Nat.eqb_neq _ _) Distinct). auto.
  Qed.

  Theorem unselected_move_keeps_predecessor old from to source victim ready :
    select false old (admit old from to source victim ready) = old.
  Proof. reflexivity. Qed.

  (* Exact graph/receipt verification is an assumption of this model,
     not something a witness or count comparison establishes by itself. *)
  Variable exact : forall a b : view, {a = b} + {a <> b}.
  Definition repair old from to source victim prepared :=
    match admit old from to source victim true with
    | Some next => if exact prepared next then Some next else None
    | None => None
    end.

  Theorem repair_requires_exact_link_update old from to source victim prepared next :
    repair old from to source victim prepared = Some next ->
    prepared = next /\ next = stage old from to /\ 0 < links next.
  Proof.
    unfold repair, admit.
    destruct (names old from), (names old to); try discriminate.
    destruct (1 <? links old) eqn:Links; simpl; try discriminate.
    destruct (n =? source), (n0 =? victim), (source =? victim); simpl; try discriminate.
    destruct (exact prepared (stage old from to)); try discriminate.
    intros [= <-]. repeat split; try assumption.
    apply Nat.ltb_lt in Links. cbn [stage links]. lia.
  Qed.
End LinkedVictim.
Print Assumptions move_keeps_victim_live.
Print Assumptions next_held_write_is_durable_on_surviving_inode.
Print Assumptions unselected_move_keeps_predecessor.
Print Assumptions repair_requires_exact_link_update.
