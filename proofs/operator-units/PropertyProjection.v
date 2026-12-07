(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.

Section projection.
Context {Name Value : Type}.
Variable equal : Name -> Name -> bool.
Definition select (key : option Name) (rows : list (Name * option Value)) :=
  match key with None => rows | Some k => filter (fun row => equal k (fst row)) rows end.

Theorem one_is_a_filter_of_all : forall name rows,
  select (Some name) rows = filter (fun row => equal name (fst row)) (select None rows).
Proof. reflexivity. Qed.

(* With no matching measurement, a nullable value stays absent; no receive
   path can turn unavailability into a fabricated count of zero. *)
Definition measure (attached : bool) (existing : option Value) :=
  if attached then existing else None.
Theorem no_owner_means_unavailable : forall value, measure false value = None.
Proof. reflexivity. Qed.
End projection.
