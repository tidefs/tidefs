(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* The cold owner uses one ordinary receipt-aware read per visited row.
   None represents a row that adds no metadata object. A real error is
   final; no suffix read is issued. The trace models read attempts, not
   individual preads within the ordinary reader. *)
Section OrderedReads.
  Context {Row Object Error : Type}.
  Variable read : Row -> (option Object + Error)%type.

  Fixpoint load (rows : list Row) : (list Row * (list Object + Error))%type :=
    match rows with
    | [] => ([], inl [])
    | row :: tail =>
        match read row with
        | inr error => ([row], inr error)
        | inl value =>
            let '(visited, result) := load tail in
            (row :: visited,
             match value, result with
             | Some bytes, inl rest => inl (bytes :: rest)
             | _, _ => result
             end)
        end
    end.

  Lemma first_failure_visits_only_prefix (prefix : list Row) bad suffix error :
    Forall (fun row => exists value, read row = inl value) prefix ->
    read bad = inr error ->
    load (prefix ++ bad :: suffix) = (prefix ++ [bad], inr error).
  Proof.
    intros Valid Bad. induction Valid as [| row tail [value Good] Valid IH].
    - simpl. now rewrite Bad.
    - simpl. rewrite Good, IH. now destruct value.
  Qed.
End OrderedReads.
