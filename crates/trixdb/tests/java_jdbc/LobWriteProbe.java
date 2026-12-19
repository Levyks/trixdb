import java.sql.*;
import java.io.*;
import java.util.Arrays;
public class LobWriteProbe {
 static String text = "ab\u65e5\ud83d\ude00".repeat(20000);
 static String direct = "ab\u65e5xy".repeat(20000);
 static byte[] bytes = new byte[100000];
 static void check(boolean b,String s) throws Exception {if(!b) throw new Exception(s);}
 public static void main(String[] a) throws Exception {
  for(int i=0;i<bytes.length;i++)bytes[i]=(byte)(i*31);
  try(Connection c=DriverManager.getConnection("jdbc:oracle:thin:@//127.0.0.1:"+a[0]+"/"+a[1],a[2],a[3]); Statement s=c.createStatement()) {
   try{s.execute("DROP TABLE lob_write_probe");}catch(SQLException ignored){}
   s.execute("CREATE TABLE lob_write_probe (id NUMBER PRIMARY KEY, c CLOB, n NCLOB, b BLOB)");
   c.setAutoCommit(false);
   int failures=0;
   for(int mode=0;mode<3;mode++){
    try {
     String expected = mode == 2 ? direct : text;
     int id=mode+1;
     try(PreparedStatement p=c.prepareStatement("INSERT INTO lob_write_probe VALUES (?, ?, ?, ?)")) {
      p.setInt(1,id);
      if(mode==0){
       Clob cl=c.createClob(); cl.setString(1,text.substring(0,50000)); cl.setString(50001,text.substring(50000));
       NClob nc=c.createNClob(); nc.setString(1,text.substring(0,50000)); nc.setString(50001,text.substring(50000));
       Blob bl=c.createBlob(); bl.setBytes(1,Arrays.copyOfRange(bytes,0,50000)); bl.setBytes(50001,Arrays.copyOfRange(bytes,50000,bytes.length));
       p.setClob(2,cl);p.setNClob(3,nc);p.setBlob(4,bl);
       check(p.executeUpdate()==1,"insert");cl.free();nc.free();bl.free();
      }else if(mode==1){
       p.setCharacterStream(2,new StringReader(text));
       p.setNCharacterStream(3,new StringReader(text));
       p.setBinaryStream(4,new ByteArrayInputStream(bytes));
       check(p.executeUpdate()==1,"insert");
      } else {
       p.setString(2,direct);p.setNString(3,direct);p.setBytes(4,bytes);
       check(p.executeUpdate()==1,"insert");
      }
     }
     c.commit();
     try(ResultSet r=s.executeQuery("SELECT c,n,b FROM lob_write_probe WHERE id="+id)){
      check(r.next(),"missing row");
      String got=r.getString(1); if(!expected.equals(got)){int k=0;while(k<Math.min(expected.length(),got.length()) && expected.charAt(k)==got.charAt(k))k++;throw new Exception("clob mismatch expected="+expected.length()+" got="+got.length()+" first="+k);}
      String national=r.getNString(2); if(!expected.equals(national)){int k=0;while(k<Math.min(expected.length(),national.length()) && expected.charAt(k)==national.charAt(k))k++;throw new Exception("nclob mismatch expected="+expected.length()+" got="+national.length()+" first="+k);}
      check(Arrays.equals(bytes,r.getBytes(3)),"blob mismatch");
     }
     System.out.println("MODE "+mode+" OK");
    }catch(Exception e){ failures++;System.out.println("MODE "+mode+" FAIL "+e);e.printStackTrace(System.out);c.rollback(); }
   }
   try{s.execute("DROP TABLE lob_write_probe");}catch(SQLException ignored){}
   if(failures!=0)throw new Exception("failures="+failures);
   System.out.println("LOB_WRITE_OK");
  }
 }
}
