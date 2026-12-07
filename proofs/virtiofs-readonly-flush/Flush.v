(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Strings.String.
From TideGuest Require Import Handles.
Local Open Scope N_scope.
(* This export grants neither writes nor POSIX locks. A flush checks the
   handle but does not release it and makes no backing-store promise. *)
Inductive decision := Unsupported | BadHandle | Success.
Definition classify reserved held := if reserved:bool then Unsupported else if held:bool then Success else BadHandle.
Definition held xs node fh := match find fh xs with Some n=>n=?node|None=>false end.
Definition check xs node fh (unused padding owner:N) := classify (negb((unused=?0)&&(padding=?0))) (held xs node fh).
Definition step xs node fh unused padding owner := (xs,check xs node fh unused padding owner).
Theorem success_exact xs n h u p o : check xs n h u p o=Success <-> (u=0 /\ p=0) /\ find h xs=Some n.
Proof. unfold check,held,classify. destruct((u=?0)&&(p=?0)) eqn:E;cbn.
 - apply andb_true_iff in E as [U P];apply N.eqb_eq in U,P. destruct(find h xs) as [v|];[destruct(v=?n) eqn:F;[apply N.eqb_eq in F|apply N.eqb_neq in F]|];intuition congruence.
 - split;[discriminate|intros [[-> ->] _];discriminate]. Qed.
Theorem unchanged xs n h u p o : fst(step xs n h u p o)=xs. Proof. reflexivity. Qed.
Theorem repeated xs n h u p o o' : step (fst(step xs n h u p o)) n h u p o'=step xs n h u p o. Proof. reflexivity. Qed.
Theorem released_is_bad xs n h o : check(remove h xs)n h 0 0 o=BadHandle. Proof. unfold check,held;rewrite removed;reflexivity. Qed.
Open Scope string_scope.
Definition code d := match d with Success=>"0"|Unsupported=>"95"|BadHandle=>"9" end.
Redirect "flush-status" Eval vm_compute in ("if reserved { "++code(classify true false)++" } else if held { "++code(classify false true)++" } else { "++code(classify false false)++" }").
