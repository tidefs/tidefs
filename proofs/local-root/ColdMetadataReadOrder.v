(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* Workers have a shared, immutable authority. Each returns the result of
   reading its assigned row, with the ordinary receipt and checksum checks.
   Completion time is not authority: the caller keeps the manifest order. *)
Section OrderedReads.
  Context {Row Object Error : Type}.
  Variable read : Row -> (option Object + Error)%type.

  Fixpoint accept (observations : list (option Object + Error))
    : (list Object + Error)%type :=
    match observations with
    | [] => inl []
    | inr error :: _ => inr error
    | inl None :: tail => accept tail
    | inl (Some bytes) :: tail =>
        match accept tail with
        | inl rest => inl (bytes :: rest)
        | inr error => inr error
        end
    end.

  Variable detached : Row -> option (option Object + Error).
  Hypothesis detached_matches : forall row result,
      detached row = Some result -> result = read row.

  Definition read_or_owner row :=
    match detached row with
    | Some result => result
    | None => read row
    end.

  Lemma read_or_owner_same row : read_or_owner row = read row.
  Proof.
    unfold read_or_owner. destruct (detached row) as [result|] eqn:observed.
    - now apply detached_matches.
    - reflexivity.
  Qed.

  Theorem ordered_windows_same_result (windows : list (list Row)) :
    accept (concat (map (map read_or_owner) windows)) =
    accept (map read (concat windows)).
  Proof.
    assert (ordered : forall parts : list (list Row),
      concat (map (map read_or_owner) parts) = map read (concat parts)).
    { induction parts as [| window rest IH]; simpl; [reflexivity|].
      rewrite map_app, IH. f_equal. apply map_ext. apply read_or_owner_same. }
    now rewrite ordered.
  Qed.

  Lemma first_refusal (prefix tail : list (option Object + Error))
      (error : Error) :
    Forall (fun observation => exists value, observation = inl value) prefix ->
    accept (prefix ++ inr error :: tail) = inr error.
  Proof.
    intros valid; induction valid as [| observation rest [value ->] ok IH].
    - reflexivity.
    - destruct value; simpl; now rewrite IH.
  Qed.
End OrderedReads.
