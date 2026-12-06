(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Lia Bool.
Import ListNotations.
(* Ends of verified mapped extents in increasing order. A hole contributes no end. *)
Theorem last_sufficient (ends:list nat) last capacity :
 In last ends -> Forall (fun e=>e<=last) ends ->
 (last<=capacity <-> Forall (fun e=>e<=capacity) ends).
Proof. rewrite !Forall_forall;intros I H;split;intros; eauto using Nat.le_trans. Qed.
Inductive action := Same | Protected | Extend | Catalog.
Definition branch {A}(cond:bool->A->A->A)(same cut grow:bool)(s p e c:A) :=
 cond same s (cond cut p (cond grow e c)).
Definition plan same cut grow := branch (fun b x y=>if b then x else y) same cut grow Same Protected Extend Catalog.
Definition frames a:= match a with Same|Protected=>0 | Extend=>4 | Catalog=>2 end.
Theorem noop_no_mutation cut grow : plan true cut grow=Same /\ frames(plan true cut grow)=0.
Proof. auto. Qed.
Theorem protected_no_mutation grow : plan false true grow=Protected /\ frames(plan false true grow)=0.
Proof. auto. Qed.
Theorem changed_budget grow : frames(plan false false grow)=2 + (if grow then 2 else 0).
Proof. now destruct grow. Qed.
Definition pad {A}(zero:A) (bytes:list A) n := bytes++repeat zero (n-length bytes).
Theorem growth_preserves {A} (zero:A) (bytes:list A) n : length bytes<=n ->
 length (pad zero bytes n)=n /\ firstn (length bytes) (pad zero bytes n)=bytes /\
 skipn (length bytes) (pad zero bytes n)=repeat zero (n-length bytes).
Proof. intro H;unfold pad;rewrite app_length,repeat_length,firstn_app,skipn_app,firstn_all,skipn_all,Nat.sub_diag;cbn;rewrite app_nil_r;intuition lia. Qed.
From Stdlib Require Import Strings.String.
Local Open Scope string_scope.
Definition arm a := match a with Same=>"Action::Same"|Protected=>"Action::Protected"|Extend=>"Action::Extend"|Catalog=>"Action::Catalog" end.
Definition render := "match (same, cut, grow) {
    (true, _, _) => " ++arm (plan true false false)++ ",
    (false, true, _) => " ++arm (plan false true false)++ ",
    (false, false, true) => " ++arm (plan false false true)++ ",
    (false, false, false) => " ++arm (plan false false false)++ ",
}".
Redirect "volume-resize" Eval vm_compute in render.
