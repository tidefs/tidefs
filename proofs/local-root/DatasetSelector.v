(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool String.

(* After validating the pool and, if supplied, the whole relative path,
   normalize exactly one CLI operand to the owner's (pool, name) pair. *)
Definition select (admits_root : bool) (pool : string) (path : option string) :=
  match path with
  | Some name => Some (pool, name)
  | None => if admits_root then Some (pool, "root"%string) else None
  end.

Theorem named_exact admits_root pool name :
  select admits_root pool (Some name) = Some (pool, name).
Proof. reflexivity. Qed.

Theorem root_exact admits_root pool target :
  select admits_root pool None = Some target <->
  admits_root = true /\ target = (pool, "root"%string).
Proof. destruct admits_root; simpl; intuition congruence. Qed.

(* A two-dataset operation may dispatch only when both resolved selectors
   identify the same pool. Individual command guards can further refuse. *)
Definition same_pool (source destination : string * string) :=
  String.eqb (fst source) (fst destination).

Theorem same_pool_exact source destination :
  same_pool source destination = true <-> fst source = fst destination.
Proof. apply String.eqb_eq. Qed.
