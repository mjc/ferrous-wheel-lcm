pragma Singleton
import QtQuick 2.15
QtObject {
    function getAppHexColor(name) { return name === "normalBackground" ? "#303030" : "#dcdcdc" }
    property var contents
    function readAllFromFile(path) { return contents }
}
