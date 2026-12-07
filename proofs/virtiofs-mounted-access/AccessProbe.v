(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool ZArith Strings.String.
Import ListNotations.
(* Expected access(2) observations on this read-only fixture, not a FUSE
   opcode dispatcher or a model of Linux credential resolution. *)
Inductive who := Owner | Other.
Inductive target := Root | File | Absent.
Inductive how := Exist | Readable | Searchable | ReadSearch | Writable.
Inductive result := Pass | Denied | ReadOnly | NoEntry.
Definition expect w t m := match w,t,m with
 | Other,_,_ => Denied (* only read requests on these two existing paths are probed *)
 | Owner,Absent,_ => NoEntry
 | Owner,_,Writable => ReadOnly
 | Owner,File,Searchable | Owner,File,ReadSearch => Denied
 | _,_,_ => Pass end.
Definition errno r:Z := match r with Pass=>0 | Denied=>13 | ReadOnly=>30 | NoEntry=>2 end.
Inductive observation := ReturnedZero | ReturnedMinusOne | ExactErrno.
Definition required r := match r with Pass=>[ReturnedZero] | _=>[ReturnedMinusOne;ExactErrno] end.
Definition holds r (rc err:Z) c := match c with ReturnedZero=>Z.eqb rc 0 | ReturnedMinusOne=>Z.eqb rc (-1) | ExactErrno=>Z.eqb err (errno r) end.
Definition matches r rc err := forallb (holds r rc err) (required r).
Theorem pass_exact rc err : matches Pass rc err=true <-> rc=0%Z.
Proof. unfold matches;cbn [required forallb holds];rewrite Bool.andb_true_r;apply Z.eqb_eq. Qed.
Theorem error_exact r rc err : r<>Pass -> (matches r rc err=true <-> rc=(-1)%Z /\ err=errno r).
Proof. destruct r;intros H;[contradiction|..];unfold matches;cbn [required forallb holds];rewrite Bool.andb_true_r,Bool.andb_true_iff,!Z.eqb_eq;reflexivity. Qed.
Definition cases w := match w with Owner=>[(Root,ReadSearch);(File,Exist);(File,Readable);(File,Searchable);(File,Writable);(Absent,Exist)]
 | Other=>[(Root,Readable);(File,Readable)] end.
Definition matrix w := List.map (fun tm=>expect w (fst tm) (snd tm)) (cases w).
Theorem owner_matrix : matrix Owner=[Pass;Pass;Pass;Denied;ReadOnly;NoEntry]. Proof. reflexivity. Qed.
Theorem other_matrix : matrix Other=[Denied;Denied]. Proof. reflexivity. Qed.
Open Scope string_scope.
Definition path t := match t with Root=>"root"|File=>"file"|Absent=>"absent" end.
Definition mask m := match m with Exist=>"F_OK"|Readable=>"R_OK"|Searchable=>"X_OK"|ReadSearch=>"R_OK | X_OK"|Writable=>"W_OK" end.
Definition error r := match r with Pass=>"0"|Denied=>"EACCES"|ReadOnly=>"EROFS"|NoEntry=>"ENOENT" end.
Definition check w tm := "expect("++path(fst tm)++", "++mask(snd tm)++", "++error(expect w (fst tm) (snd tm))++")".
Definition run w := String.concat " || " (List.map (check w) (cases w)).
Set Printing Width 2000.
Redirect "probe-owner-access" Eval vm_compute in (run Owner).
Redirect "probe-other-access" Eval vm_compute in (run Other).

Definition c_test c := match c with ReturnedZero=>"rc == 0" | ReturnedMinusOne=>"rc == -1" | ExactErrno=>"actual == expected" end.
Definition c_pred r := String.concat " && " (List.map c_test (required r)).
Redirect "probe-access-result" Eval vm_compute in ("expected == 0 ? "++c_pred Pass++" : "++c_pred Denied).
