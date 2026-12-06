(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia Strings.String.
Import ListNotations.
(* Input is an 8-byte size/padding argument and a NUL-terminated key in the
   same region, as used by the Linux virtiofs frontend. Linux limits the key
   to 255 bytes excluding NUL. The existing xattr shape and node gate checks
   the reply buffer, caller, padding and lifetime before dispatch. *)
Definition accepts n := (9 <=? n) && (n <=? 264).
Theorem bounded n : accepts n=true <-> 1 <= n-8 <= 256 /\ 8 <= n.
Proof. unfold accepts;rewrite Bool.andb_true_iff,!Nat.leb_le;lia. Qed.
Inductive kind := BadName | Other | User.
Definition classify (terminated empty embedded prefix bare:bool) :=
 if negb terminated || empty || embedded then BadName else
 if prefix then if bare then BadName else User else Other.
Theorem user_exact t e i p b : classify t e i p b=User <->
 t=true /\ e=false /\ i=false /\ p=true /\ b=false.
Proof. destruct t,e,i,p,b;cbn;intuition congruence. Qed.
Inductive action := Invalid | Unsupported | CheckInode.
Definition route k := match k with BadName=>Invalid|Other=>Unsupported|User=>CheckInode end.
Definition inspected (valid:bool) := if valid then 61 else 5.
Definition errno k ok := match route k with Invalid=>22|Unsupported=>95|CheckInode=>inspected ok end.
Theorem absence_only k ok : errno k ok=61 <-> k=User /\ ok=true.
Proof. destruct k,ok;cbn;intuition congruence. Qed.
Theorem never_empty_success k ok : errno k ok<>0. Proof. destruct k,ok;discriminate. Qed.
Open Scope string_scope.
Definition outcome k := match route k with Invalid=>"Some(22)"|Unsupported=>"Some(95)"|CheckInode=>"None" end.
Definition code n := if Nat.eqb n 61 then "61" else "5".
Set Printing Width 1200.
Redirect "getxattr-key" Eval vm_compute in ("match name.strip_suffix(&[0]) { None => "++outcome (classify false false false true false)++", Some(k) if k.is_empty() || k.contains(&0) => "++outcome (classify true true false false false)++", Some(k) => match k.strip_prefix(b""user."") { None => "++outcome (classify true false false false false)++", Some([]) => "++outcome (classify true false false true true)++", Some(_) => "++outcome (classify true false false true false)++" } }").
Redirect "getxattr-absent" Eval vm_compute in ("if valid { "++code(inspected true)++" } else { "++code(inspected false)++" }").
