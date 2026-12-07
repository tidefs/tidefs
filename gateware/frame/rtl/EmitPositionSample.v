(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Strings.String Strings.Ascii Lists.List Numbers.DecimalString.
Require Import PositionRead PositionSample.
Import ListNotations.
Local Open Scope string_scope.
Definition var p := match p with First=>"first" | Middle=>"lo" | Last=>"last" end.
Definition get_rs p (k:string->string->list string) (indent:string) :=
  (indent ++ "let " ++ var p ++ " = word(" ++ (match part p with Low=>"low" | High=>"high" end) ++ ")?;") :: k (var p) indent.
Definition branch_rs (b:string) (y n:string->list string) (i:string) :=
  ([(i ++ "if " ++ b ++ " {")%string] ++ y (i ++ "    ")%string ++ [(i ++ "} else {")%string] ++ n (i ++ "    ")%string ++ [(i ++ "}")%string])%list.
Definition op sep (a b:string) := a ++ sep ++ b.
Definition body := attempt get_rs branch_rs (op " < ") (op " == ")
  (fun hi lo i=>[(i ++ "return Ok(u64::from(" ++ hi ++ ") * (1u64 << 32) + u64::from(" ++ lo ++ "));")%string])
  (fun next i=>[(i ++ "floor = " ++ next ++ ";")%string])
  (fun i=>[(i ++ "return Err(regressed());")%string]) "floor" "        ".
Definition source := String.concat (String (ascii_of_nat 10) EmptyString)
  (["{";"    let mut floor = 0;"; ("    for _ in 0.." ++ NilZero.string_of_uint (Nat.to_uint budget) ++ " {")%string] ++
   body ++ ["    }"; "    Err(unstable())"; "}";""])%list.
Set Printing Width 100000.
Redirect "position_sample" Eval vm_compute in source.
